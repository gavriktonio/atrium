# 0034: Learning from dismissals

Status: Accepted (2026-11-15). Builds on [0030](0030-inbox-items.md) and
[0033](0033-email-classification.md).

## Context
The email classifier (ADR 0033) learns from what the user does in the
Inbox. Until now a dismissal said only one thing: when every item of an
email was dismissed, the scorer was taught, weakly, that the email needed
nothing (`fyi`, weight 2). That is often wrong. An item is also dismissed
because the work was done already, or because the item was right but its
project or date was not; both then teach the scorer the opposite of the
truth. And the models never hear why: the 4b and the 27b make the same
mistake for the same sender again.

Anton asked for an optional short comment when dismissing, saying why the
proposed action is wrong, used to improve classification (the task
"Polish the email models learning loop").

## Decision

### Saying why
`inbox.feedback` (`POST /v1/inbox/{id}/feedback`, scope `inbox:review`)
records on an item a reason, a comment of at most 300 characters, both,
or neither (which clears it). The reasons:

| Reason | Means |
|---|---|
| `not_for_me` | the source needed nothing from the user |
| `already_done` | it did, but it was handled already |
| `wrong_details` | right to propose something, wrong details (project, date, task, kind) |
| `automated` | automated or bulk mail |

It is a separate operation, not a field of `inbox.dismiss`, because the
app sends a dismissal only after its Undo runs out: the reason can come
before or after it, in any state. Items carry it as `feedback`.

In the app, Dismiss only dismisses. For an email's item, the "Dismissed"
message has *Give a reason*, which opens a popup with the four reasons
and a note; it stays until sent or cancelled, and Send needs a reason (the
note is optional). Changed on 2026-11-15 from buttons inside the message,
which vanished with it.

### What learns from it
- **The scorer**, as labels. All of an email's items dismissed, with a
  reason: `already_done` or `wrong_details` mean it did need the user
  (its own actionable label, else `ask`); `automated` is `notification`
  and `not_for_me` is `fyi`. A reason given weighs as much as an accepted
  item (5); a plain dismissal stays a weak `fyi` (2).
- **The models**, as lessons. Each email with feedback becomes a lesson:
  its sender, subject, the items proposed, the reason and the comment.
  When an email is classified, up to four lessons go into the triage and
  extraction prompts (`email_triage/v2`, `email_extract/v2`): those from
  the same sender first, then those whose embedding is at least 0.6
  similar. Measured on 50 Gmail messages, unrelated mail sits at
  0.15–0.4 and 0.3% of pairs from different senders reach 0.6. The
  prompts say the user's feedback outranks the general guidance.

Gmail's lessons are built on the hub from its items and its embeddings;
work mail's in the app, from the hub's items and the embeddings kept on
the Mac. A comment the user writes goes to the hub with the item, as the
item's title does.

### Not now
Feedback when accepting (an item accepted with edits already teaches the
scorer its label); a "never from this sender" rule (a lesson from the
same sender does this through the models); lessons from emails promoted
from the Skipped log, which carry no words.

## Consequences
- One click fixes the most common wrong lesson: handled-already mail
  taught as needing nothing.
- The models change their answer for a sender from the first comment,
  long before the scorer has enough rows to refit. In the eval set, an
  email that becomes a task without feedback is skipped as `fyi` with a
  lesson from the same sender (cases `e17`, `e18`).
- Prompts grow by up to four lines when lessons apply; nothing changes
  when none do.
- Lessons are read from the last 200 emails with feedback per mailbox;
  older ones only live on in the scorer's labels.
