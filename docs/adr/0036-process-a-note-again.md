# 0036: Processing a meeting note again

Status: Accepted (2026-11-15). Amends [0031](0031-meeting-notes.md).

## Context
ADR 0031 let a meeting note be processed once: after the agent completed
it, Process was ticked for good, and a note pushed and processed was done
and left the Inbox, where the app could no longer reach it. Anton wants
to process a note again, with a different model for example, after it
was processed.

## Decision
- **Any note no agent is processing can be processed.** That includes one
  processed before, done or not. `inbox.process_note` (and
  `inbox.handoff` on a note) records the new thread; `processing_since`
  restarts.
- **A done note comes back while it runs.** Its state goes back to ready,
  "Processing…", and it is done again when the agent completes it.
  Given back with `inbox.return`, it is done again at once, with the
  reason.
- **A fresh take.** The agent gets the same first message as the first
  time and is not told about the earlier run's items. Those items stay as
  they are, so the runs can be compared side by side. Duplicates are
  possible. `made` counts only what the latest run added.
- **In the app**, a processed note has **Process again** (R) next to the
  ticked step. The Inbox ends with a folded **Done** section: the meeting
  notes done in the last 14 days, where Process again also works. The
  pane's history names the model of the last hand-off.

## Consequences
- Trying another model on a note is a click away, and both runs' items
  sit under the note.
- A note can come back into the Inbox after it left, while an agent works
  on it again.
- A second run can repeat items from the first; the user dismisses the
  ones they don't want.
