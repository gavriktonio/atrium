# Email

Both mailboxes end up as inbox items: one item per action an email asks
for, with the email as the source ([ADR 0030](../adr/0030-inbox-items.md)).
Everything else goes to the Skipped log. Email is classified by models on
the Mac only ([ADR 0033](../adr/0033-email-classification.md)), so mail
that arrives while the Mac is off waits until it is back.

- **Personal Gmail** is read on the hub through the Gmail API, as the
  user, read-only, with Pub/Sub pull for new mail.
- **Work Microsoft 365** can't be forwarded or read through Graph (the
  tenant blocks both), so the Atrium app on the Mac reads Apple Mail's
  local store. Work bodies never leave the Mac.

## At a glance

| | |
|---|---|
| Code | Gmail: [`connectors/google/src/gmail.rs`](../../connectors/google/src/gmail.rs), [`oauth.rs`](../../connectors/google/src/oauth.rs); hub: [`gmail.rs`](../../apps/hub/src/gmail.rs), [`messages.rs`](../../apps/hub/src/messages.rs), [`local_jobs.rs`](../../apps/hub/src/local_jobs.rs), [`classify.rs`](../../apps/hub/src/classify.rs); classifier: [`crates/ai/src/email/`](../../crates/ai/src/email/mod.rs); work mail: [`applemail.rs`](../../apps/edge/client/src/applemail.rs), [`workmail.rs`](../../apps/edge/client/src/workmail.rs) |
| Track | M8 |
| Decisions | [0003](../adr/0003-ai-policy.md) AI policy, [0030](../adr/0030-inbox-items.md) inbox items, [0033](../adr/0033-email-classification.md) email classification, [0034](../adr/0034-learning-from-dismissals.md) learning from dismissals |
| Operations | `messages.list`, `messages.get` (scope `messages:read`), `local_jobs.status` (`inbox:read`), `email.classify` (`inbox:add`), `inbox.feedback` (`inbox:review`) |
| Status | Running: Gmail on the VPS since 2026-11-15, work mail in the app on the Mac |

```mermaid
flowchart LR
  subgraph vps["Hub (VPS)"]
    gm["Gmail loop"] --> msgs[("messages")]
    gm --> q[("local_jobs<br/>email.classify")]
    q --> cls["classify.rs"]
    cls --> inbox[("inbox items,<br/>Skipped log")]
  end
  subgraph mac["Mac"]
    ollama["Ollama<br/>embedding, 4b, 27b"]
    app["Atrium app<br/>work-mail watcher"]
    mail[("Apple Mail store")]
  end
  gmail["Gmail"] -- "Pub/Sub pull,<br/>history.list" --> gm
  cls -- "local only" --> ollama
  mail -- "read-only" --> app
  app -- "local only" --> ollama
  app -- "items and skips,<br/>no bodies" --> inbox
```

## Gmail

- **Sign-in.** A service account can't read a consumer mailbox, so the hub
  reads as the user: an OAuth Desktop client in the user's Google Cloud
  project, signed in once on the Mac with `atrium-hub gmail sign-in`
  (loopback redirect with PKCE). The refresh token goes into the hub's
  secrets. The app must be published, or Google expires the token after
  seven days. Scopes: `gmail.readonly` and `pubsub`; nothing in the
  mailbox is ever changed.
- **New mail.** `users.watch` makes Gmail post a note to a Pub/Sub topic
  whenever the inbox changes. The hub long-pulls the subscription, so it
  needs no public endpoint. The watch lapses after seven days and is
  renewed once a day. Without a topic the hub polls every 3 minutes; with
  one it still reads every 15 minutes in case a note was lost.
- **What changed.** `history.list` from the stored history id lists the
  messages added to the inbox. A history id older than about a week
  answers 404; then the hub lists the last week of inbox mail and starts
  from the profile's history id. The first run reads `backfill_days` (2).
- **Once each.** New messages are stored, one `email.classify` job is
  queued per message, and `message.received` is announced. The cursor
  moves only after that. A message and its job have unique keys, so a
  restart or a repeated note never stores or classifies one twice. Notes
  are acknowledged after the mail is read.
- **Retention.** Bodies (plain text, from the HTML when there is no text
  part, cut at 64 KB) are kept `retention_days` (90). Then the body is
  dropped and the sender, recipients, subject, Gmail's excerpt, labels and
  bulk-mail headers (`List-Id`, `List-Unsubscribe`, `Precedence`) stay.

```sh
atrium-hub gmail status      # address, cursor, watch expiry, last error
atrium-hub gmail sync        # read new mail once
atrium call messages.list text=invoice   # from any machine with the CLI
```

## Local-only jobs

Some AI jobs may only run on the user's own machines: email
classification is the first. [`local_jobs.rs`](../../apps/hub/src/local_jobs.rs)
keeps them until the Mac answers.

- Jobs are rows in `local_jobs` with a unique key
  (`email.classify:personal:<message id>`). Payloads hold references, not
  content.
- One runner takes pending jobs in the order they were queued. A handler
  that finds the model unreachable puts its job back uncounted; the rest
  of the pass runs with `offline` set, so bulk mail is still decided by
  its headers and everything else waits without trying the Mac again. The
  runner looks again every minute, and at once when a job is queued.
  Other failures are retried after 1, 2, 4, 8 minutes; the fifth marks
  the job failed.
- Jobs cut off by a restart run again. Finished and failed jobs are kept
  for 30 days.
- `local_jobs.status` (`GET /v1/local-jobs`) gives the pending count per
  kind and since when the model has been unreachable, for "N emails
  waiting for the Mac".

## Classification

One pipeline for both mailboxes, in [`crates/ai/src/email/`](../../crates/ai/src/email/mod.rs)
([ADR 0033](../adr/0033-email-classification.md)):

```mermaid
flowchart LR
  e["email"] --> r{"rules"}
  r -- "bulk" --> skip["Skipped log"]
  r -- "else" --> s{"scorer<br/>p(needs you)"}
  s -- "< 0.25" --> skip
  s -- "> 0.75" --> x["extractor<br/>qwen3.8:27b"]
  s -- "unsure, or no trusted head" --> t{"triage<br/>qwen3.5:4b"}
  t -- "skip label" --> skip
  t -- "actionable" --> x
  x -- "items" --> items["one inbox item each"]
  x -- "none" --> skip
```

1. **Rules** ([`rules.rs`](../../crates/ai/src/email/rules.rs)), no
   model: Gmail's `SPAM`, Promotions and Social labels; Apple Mail's
   Transactions, Updates and Promotions for work mail; `Precedence:
   bulk|list|junk`; `Auto-Submitted`; one-click unsubscribe; a list
   unsubscribe from a no-reply sender; calendar replies. Mail Apple marks
   urgent or high-impact is never skipped by a rule.
2. **Scorer** ([`head.rs`](../../crates/ai/src/email/head.rs)): the
   sender, subject and start of the body embedded with
   `qwen3-embedding:0.6b`, and a logistic-regression head over the eleven
   labels. It is used only once its held-out accuracy reaches 0.8.
3. **Triage** (`email_triage/v2`): one label and a reason, from
   `qwen3.5:4b`, or from the 27b when it is loaded already.
4. **Extraction** (`email_extract/v2`): the 27b with the projects, people
   and the open tasks closest to the email; one item per ask, its project,
   assignee, priority, the deadline's words (resolved in Rust), a task it
   changes, a meeting's time, the sentence that asks, a reason.

Labels: `ask`, `reply`, `meeting`, `task_change` need the user;
`newsletter`, `promotion`, `receipt`, `notification`, `fyi`,
`calendar_echo`, `spam` don't. Items become actions
([`inbox.rs`](../../crates/ai/src/email/inbox.rs)): a task ("Reply to X
about Y" for a reply), a calendar entry when the email names a time and
the mailbox has a `calendar` (else a task "Schedule …"), or a change to
the task it names. Every item of one email shares the source key
`email:<mailbox>:<message id>`; adding them again changes nothing.

Small models stay loaded 60 seconds and the extractor 10 minutes, so a
batch loads each once and the Nemotron transcription adapter, which
refuses to run beside other loaded models, isn't blocked for long.

### Learning
[`labels.rs`](../../crates/ai/src/email/labels.rs) keeps each email's
embedding and label. The head is refit at most once a day, or after
twenty new labels, from: rule and model answers (weight 1); "Make an
item" from the Skipped log (`ask`, 5); items accepted or completed (their
label, 5); emails whose items were all dismissed (`fyi`, 2, or what the
reason says, 5). The newest fifth of the corrections is held out, and a
new head replaces the old one only if it isn't worse on them. Gmail's
labels live in the hub's database; work mail's in `workmail.sqlite` on
the Mac.

Dismissing an email's item can say why
([ADR 0034](../adr/0034-learning-from-dismissals.md)): the app's
"Dismissed" message has *Give a reason*, a popup with *Not for me*,
*Handled already*, *Wrong details*, *Automated* and a note, which stays
until sent (`inbox.feedback`). A plain dismissal is a weak lesson, one
with a reason a strong one.

| Reason given (all items dismissed) | The scorer learns |
|---|---|
| none | `fyi`, weight 2 |
| Not for me | `fyi`, 5 |
| Automated | `notification`, 5 |
| Handled already, Wrong details | its actionable label (else `ask`), 5: it did need you |

The comments reach the models as lessons
([`lessons.rs`](../../crates/ai/src/email/lessons.rs)): for each email,
up to four earlier emails with feedback, from the same sender first,
then those at least 0.6 similar by embedding, go into the triage and
extraction prompts with what was proposed and what the user said. They
change the answer for a sender from the first comment, before the
scorer has refit.

### The endpoint
`POST /v1/email/classify` takes an email (sender, recipients, subject,
body, headers, labels) and answers the decision: skipped with a label and
reason, or the items. Nothing is stored.

- On the hub: operation `email.classify`, scope `inbox:add`; 503 while
  the Mac is away. The models see only what the token may read, since
  they can be asked to repeat their prompt: projects and open tasks of
  its `tasks:read` accounts (people only with one), and the mailbox's
  lessons and scorer only with `messages:read` for that mailbox.
- In the Atrium app on the Mac: `http://127.0.0.1:7412/v1/email/classify`,
  without a token, like Ollama. It answers 403 to web pages: a request
  with an `Origin`, or with a `Host` that is a name rather than an address
  (DNS rebinding).

```sh
curl -s localhost:7412/v1/email/classify -H 'content-type: application/json' \
  -d '{"mailbox":"test","message_id":"1","subject":"Lunch?","body":"Can we meet Friday at 12?",
       "from":{"email":"ada@example.org"}}'
```

### Evals
Invented emails in [`crates/ai/evals/email/`](../../crates/ai/evals/email/README.md),
with what should happen to each:

```sh
cargo run -p atrium-ai --bin email-eval            # 18/18 on the Mac, 2026-11-15
```

## Work mail

The Atrium app watches the chosen Apple Mail account every minute, reads
new mail read-only from the store ([probe findings](../apple-mail-probe.md)),
runs the pipeline on the Mac, and sends the hub only the items (title,
sender, date, a one-line reason) and, for skipped mail, the sender,
subject, date and why ([work mail in the app](edge.md#work-mail-from-apple-mail)).
It needs Full Disk Access and an account chosen in Settings → Capture and
keys → Work mail. The sentence that asked for each item stays in
`workmail.sqlite` on the Mac, so the app can show the whole email with it
highlighted under the item's *Where it came from*, read from Apple Mail.

## Related

- [Inbox items](../adr/0030-inbox-items.md): what classified mail becomes
- [AI router](ai-kb.md#ai-router): providers and privacy classes
- [Deploy runbook: Gmail](../deploy.md#gmail)
