# 0031: Meeting notes

Status: Accepted (2026-11-14), amended by [0036](0036-process-a-note-again.md)
and [0042](0042-meeting-attendees-in-openwhispr.md).
Amends [0030](0030-inbox-items.md); builds on
[0001](0001-systems-of-record.md) and [0016](0016-calendars-and-google-projection.md).

## Context
ADR 0030 gave meeting notes a place in the Inbox: one item per finished
OpenWhispr note, with Push to Notion and Process. It left open how notes
get there, how a note finds its meeting, what happens when Notion has no
entry for it, and who processes it. Anton asked (in the task "Meeting
notes (M5)") for meetings that already happened to come in too, for
notes to find their meetings in Notion, and for a note that finds none to
offer adding the meeting to Notion, choosing where.

## Decision

### The watcher
- The Atrium app on the desktop reads OpenWhispr's SQLite database
  read-only every minute (`meeting_notes` in `edge.yaml`: on by default,
  the database's path). A note counts once it has a transcript and a
  summary (OpenWhispr's enhanced notes) and is not deleted. Notes recorded
  before the app ran come in too.
- Each note goes to `inbox.add` with the key `openwhispr:<note>`. A file
  in the app's data folder remembers which version of each note was
  sent, so an unchanged note is not sent again.
- **Corrections follow.** Adding a note again with the same key, after it
  was edited in OpenWhispr, refreshes its title, summary, people and
  length, until it is pushed. After that OpenWhispr and the item part.
- People are the transcript's named speakers and the calendar invite's
  names; the length is the transcript's last timestamp.

### Finding the meeting
- The hub fills in `note.meeting` (with the entry's title and page) when
  a note is added: the **Notion** entry its recording overlaps most, words
  shared with the note's title breaking ties. Google entries never match,
  since the summary goes to a Notion page. A note without a length counts
  as 30 minutes. A note that matched nothing looks again when it is
  refreshed or pushed.
- A note's account is its meeting's, for who may see it.

### Push to Notion
- `inbox.push_note` takes where to push: nothing (the entry it matched),
  `meeting` (another Notion entry), or `create` (a new entry in a Notion
  calendar: its title, time, project and kind, defaulting to the note's
  title and time).
- On an existing page the summary goes right below a heading named "AI
  Summary" when the page has one, else at the end under a new one. A new
  entry gets the summary as its body. Both write through the calendar
  queue of the outbox (`meeting.add_section`, `meeting.create`); a page
  that already holds the summary's first block is left alone, so a retry
  never adds it twice.
- The card and the pane have a **Goes to** picker: the Notion entries
  that day, the matched one chosen, and *Create a new calendar entry*.
  That opens the New entry sheet filled from the note (its name,
  calendar, time, kind and project; Notion calendars only), and adding
  the entry pushes the note. A note that matched nothing has **Add to
  Notion**, which opens the same sheet. A chosen entry stays on the
  device until the push.

### Process
- Process is the hand-off of a note: the same popup (machine, agent, an
  optional comment, *Anything to look out for*), the same thread, here or
  on another machine. `inbox.process_note` (or `inbox.handoff` on a note)
  records the thread; unlike a suggestion, the note **stays** in the
  Inbox, "Processing…", so it can still be pushed.
- The agent's first message carries the note's summary, people and
  meeting, and asks for one item per action with `--source-key
  note:<note>` (items with that key show under the note, as coming from
  it), each quoting the passage it comes from (`--quote`, kept as the
  source's `excerpt`), checking existing tasks first. It never writes to
  Notion.
- Every next step becomes an item, whoever it is assigned to, not only
  the user's: a task is assigned to the person the note names (their
  person id from `atrium projects`), unassigned when nobody is named or
  the person can't be matched, and the user's when nobody owns it and it
  plausibly falls to them. The user still decides each item. Points that
  are only information stay out.
- The agent finishes with `inbox.complete` without an action: the note is
  ticked processed, with the number of items added since processing
  began. `inbox.return` stops the processing with a reason.
- A note pushed and processed is done.

## Consequences
- Meetings flow as ADR 0001 says: OpenWhispr → Notion meeting page, with
  the user correcting the summary first and deciding each step.
- Notion stays the source of truth: a meeting it doesn't have is added to
  it, not kept elsewhere.
- The match is a guess. Two Notion entries at the same time (a pre-test
  and the test itself) can pick the wrong one; the pane shows which and
  lets the user choose another before pushing.
- The watcher depends on OpenWhispr's unversioned schema. A changed
  column stops it with a warning in the log instead of guessing.
- The transcript stays on the Mac. The agent gets the summary; on the Mac
  it can read the transcript read-only.
