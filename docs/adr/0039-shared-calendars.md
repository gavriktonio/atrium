# 0039: Shared calendars: recurring series and calendar connections in Notion

Status: Accepted (2026-11-17). Builds on [0016](0016-calendars-and-google-projection.md),
whose one-way projection becomes one connection among many; amends
[0002](0002-hosting-and-isolation.md) with one public port, for
subscribe links only.

## Context
The calendar features worked for one person: Anton's Notion and Google
calendars in the Atrium app, and one Google calendar that Notion entries
were copied into, set up in the hub's YAML. The other people on the work
projects don't use the app. They work in Notion and in their own calendar
apps, and they should get the same calendar features.

- **Recurring meetings are copied by hand.** TRL Calendar has a *Weekly
  Tech meeting* every Monday, a *Weekly high-level catch-up* every
  Tuesday and a *WP3 Bi Monthly* every other Friday, each one a page
  someone made. Single weeks often move to another time. Notion has no
  repeating entries. Its repeating templates make one page when the
  period comes round, so the next weeks never show and nothing reaches
  other calendars ahead of time.
- **Only Anton's calendar receives entries**, and only through the hub's
  config. Others need their own feeds, filtered to their projects or to
  the meetings they attend. People who edit in their own calendar should
  be able to change the shared entry, where they are allowed to.
- Constraints: the hub is on the tailnet only. Secrets never live in Notion
  or the repository. Every external write goes through the outbox and the
  audit log. A Google service account can write to any calendar its owner
  shares with it, personal or Workspace, without anyone signing in.

## Decision

### Two control databases in Notion
People control recurring series and calendar connections from two Notion
databases, in the workspace whose calendars they cover. The hub's config
lists them in a new `calendars:` section, which also names the calendar
each one serves. Their property names are fixed (see
[Calendars and meetings](../components/calendar.md)); other properties are
allowed. On every row, Atrium keeps a text property named `Atrium` saying
what it does with the row or what is wrong ("Share the calendar with
the service account `atrium-…@….iam.gserviceaccount.com`"). That way
people without the app see problems where they made them.

### Recurring series
- **A row is a series**: a title, `When` (the first occurrence, whose
  times give the length), `Repeat` (Daily, Weekdays, Weekly, Every 2
  weeks, Monthly, Monthly on the weekday, Yearly), `Every` (an interval),
  `On` (week days), `Until` (an optional end date) and `Rule` (an RFC 5545
  `RRULE` that replaces the others, for people and agents who need more).
  Each other property with the same name and type as one in the series'
  calendar (Type, Project, people, a meeting link) is copied to every
  occurrence.
- **Occurrences are real pages** in the calendar, made **8 weeks ahead**
  and extended every day. Meeting notes can then be added to each one,
  Notion's views show them, and every connection sends them like any
  other entry. Times are kept in the calendar's zone, so a 13:30 meeting
  stays at 13:30 across daylight saving.
- **Each occurrence is its series plus its date.** The hub keeps a table
  of the occurrences it made, with the property values it last wrote. The
  page is created with an idempotency key built from the series and the
  date, so a retry never makes two. The page links back to the series
  when the calendar has a relation to the series database.
- **Editing the series changes every future occurrence**, one property at
  a time. A property someone changed on one occurrence keeps that change.
  If one week's meeting was moved to 14:00, a new title still reaches it,
  but a new time doesn't. Past occurrences are never changed.
- **A removed occurrence stays removed.** A future occurrence page that is
  trashed in Notion is remembered and never made again, whatever happens
  to the series.
- **Dates that leave the rule** (a new day, an earlier `Until`, a trashed
  series row) lose their future occurrences to Notion's trash, unless
  someone changed them by hand. Those are left alone. If more than half
  of the series disappear at once (more than two), the hub refuses the
  pass, the same guard the projection uses.
- These writes go through the outbox as `series`, in the calendar's queue
  (`notion-calendar:<account>`). Entries know their series: `Event.series`
  in the model and `series` in `meetings.*`.

### Calendar connections
- **A row is one outgoing calendar.** It has a `Person` (whom it is for),
  a `Provider` (`Google` or `Link`), a `Calendar` (the Google calendar's
  id), filters (`Projects`, `People`, `Kinds`), `Access` (`Read only`,
  `Read and write`) and a `Link` that Atrium fills in for a subscribe link.
- **Filters**: an entry goes to the calendar when it matches every filter
  that is set, and any value within one. `Projects` keeps entries of
  those projects, and `People` keeps entries any of them attends.
  `Kinds` defaults to meetings. The window is the projection's: 7 days
  back and 120 ahead.
- **A connection only reaches its own workspace**: the calendars the
  config lists for its database. A work connection never sees personal
  calendars, the user's shown Google calendars or another workspace.
- **Google**: the person creates a calendar for it (e.g. "TRL") and shares
  it with the hub's service account with *Make changes to events*.
  Sharing it is their consent. Atrium owns the events it writes there and
  keeps them in step the way the projection does: hashes, deterministic
  ids, a drift check every 6 hours and the mass-delete guard, now per
  connection.
- **Link**: a read-only ICS feed that any calendar app can subscribe to
  (Google, Outlook, Apple). Calendar apps fetch it from their own
  servers, so it must be on the internet. The hub serves it on a second
  listener, on the VPS's public port 443, that serves nothing but
  `GET /ics/<token>.ics`:
  - HTTPS with a Let's Encrypt certificate the hub gets and renews itself
    (TLS-ALPN-01 on that port, so no proxy and no port 80, which Hermes's
    Caddy holds), for a name that points at the VPS (an `sslip.io` name
    needs no DNS setup), or a certificate from files. A public address
    without TLS is refused by the config check.
  - The token (192 random bits) is the only secret. It is made when the
    link is written to the row, so it is never in the outbox; the hub
    keeps only its hash, and never logs it.
  - Connections at once, the handshake and a connection's life are
    limited before TLS; then requests per minute per address, requests at
    once and time per request. Unknown paths and tokens are the same 404.
  - The unit gets one capability, `CAP_NET_BIND_SERVICE`, for port 443.
  Atrium writes the link into the row's `Link`. Clearing it issues a new
  link, and deleting the row revokes it. Anyone who can read the database
  can read the link; they can read the calendar in Notion anyway.
- **The config's `projection` stays** and becomes the connection named
  `config` (one way, unchanged). Removing a row deletes the events Atrium
  put in its calendar.

### Two-way connections (Google, `Read and write`)
- Every 5 minutes the hub lists the events changed in the calendar since
  it last looked.
- **An edit to an event Atrium put there** (title, time, place) is written
  to the Notion entry through the outbox, as the connection, and reaches
  everyone else from there. Changes are compared field by field with what
  Atrium last sent. When Notion and the calendar both changed a field,
  the later edit wins.
- **A delete removes the entry only from that calendar**: Atrium remembers
  it and stops sending it. Notion and other people's calendars keep it.
- **A new event made in the calendar** (not a repeating one) becomes an
  entry in the connection's home calendar, the first one the config
  lists. It gets the row's project when exactly one is set, the person as
  an attendee and the kind Meeting. Atrium adopts the event (same id)
  instead of adding a copy. This is why connections write into a
  calendar made for them, not someone's main calendar.
- An edit is taken only for an entry the connection sends, and only when
  the entry's account is writable. Anything else is overwritten as in
  one-way. One-way connections keep today's rule: edits made in the
  calendar are overwritten at the next check.

### Authorization
- **Notion's permissions decide who controls the calendars**: whoever can
  edit the two databases can add series and connections. A row can only
  reach the calendars of its own workspace, can only write to a calendar
  its owner shared with the service account, and can only write back
  where the account is writable. Every write is audited with the row as
  the actor (`series`, `connection:<row>`).
- No new token scopes: these are hub jobs, not API callers.
  `calendar.status` lists the connections and series to tokens that may
  read their workspace's meetings.
- No secrets in Notion: Google is reached with the service account key on
  the hub, and the hub generates feed tokens.

### Foundation
- `apps/hub/src/calendar.rs` is split by job: syncing sources, writes,
  connections (the planner, once per connection), series, and feeds.
- The `projection` table becomes `connection_items`, keyed by connection
  and entry. Each row keeps what was last sent (the base for two-way
  merges) and an `excluded` state. The existing rows move to the `config`
  connection.
- What a connection sends is described independently of the provider
  (title, times, zone, place, description, link), then written as
  Google's JSON or as ICS.

## Consequences
- People without the app add a series or a connection in Notion and see
  the result there: the occurrences, events in their calendar, and the
  `Atrium` text on the row.
- Notion gets more pages: about 8 per weekly series and 40 per daily
  one. They are ordinary entries.
- Subscribe links put one listener on the internet (port 443, feeds
  only); the API and MCP stay on the tailnet. Each Google connection needs
  its calendar shared with the service account.
- The work account must be writable for series, status texts and two-way
  edits; it already is.
- Not covered: Outlook/Microsoft 365 and CalDAV calendars (new providers
  fit the connection model; Microsoft needs OAuth as each user),
  invitations and RSVP, editing a whole series from a calendar app, and
  repeating events made in a connected calendar (made in the Recurring
  events database instead).
