# Email

Both mailboxes end up as inbox items: one item per action an email asks
for, with the email as the source ([ADR 0030](../adr/0030-inbox-items.md)).
Email is classified by a model on the Mac only, so mail that arrives
while the Mac is off waits on the hub until it is back.

- **Personal Gmail** is read on the hub through the Gmail API, as the
  user, read-only, with Pub/Sub pull for new mail.
- **Work Microsoft 365** can't be forwarded or read through Graph (the
  tenant blocks both), so the Atrium app on the Mac reads Apple Mail's
  local store. Work bodies never leave the Mac.

## At a glance

| | |
|---|---|
| Code | [`connectors/google/src/gmail.rs`](../../connectors/google/src/gmail.rs), [`oauth.rs`](../../connectors/google/src/oauth.rs); hub: [`gmail.rs`](../../apps/hub/src/gmail.rs), [`messages.rs`](../../apps/hub/src/messages.rs), [`local_jobs.rs`](../../apps/hub/src/local_jobs.rs) |
| Track | M8 |
| Decisions | [0003](../adr/0003-ai-policy.md) AI policy, [0030](../adr/0030-inbox-items.md) inbox items |
| Operations | `messages.list`, `messages.get` (scope `messages:read`), `local_jobs.status` (`inbox:read`) |
| Status | Gmail and the waiting queue built, to be set up ([runbook](../deploy.md#gmail)); classifier and Apple Mail next |

## Gmail

```mermaid
flowchart LR
  gmail["Gmail"] -- "users.watch" --> topic["Pub/Sub topic"]
  topic --> sub["pull subscription"]
  sub -- "long pull" --> hub
  subgraph hub["Hub"]
    loop["mailbox loop<br/>gmail.rs"] --> msgs[("messages")]
    loop --> jobs[("local_jobs<br/>email.classify")]
  end
  loop -- "history.list from the cursor,<br/>messages.get" --> gmail
```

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
classification is the first. The router answers such a job with
`Unavailable` when no local model answers; [`local_jobs.rs`](../../apps/hub/src/local_jobs.rs)
keeps it until one does.

- Jobs are rows in `local_jobs` with a unique key
  (`email.classify:personal:<message id>`). Payloads hold references, not
  content.
- One runner takes pending jobs in the order they were queued. A handler
  that finds the model unreachable puts its job back uncounted and ends
  the pass; the runner looks again every minute, and at once when a job
  is queued. Other failures are retried after 1, 2, 4, 8 minutes; the
  fifth marks the job failed.
- Jobs cut off by a restart run again. Finished and failed jobs are kept
  for 30 days.
- `local_jobs.status` (`GET /v1/local-jobs`) gives the pending count per
  kind and since when the model has been unreachable, for "N emails
  waiting for the Mac" in the Inbox.

## Related

- [Inbox items](../adr/0030-inbox-items.md): what classified mail becomes
- [AI router](ai-kb.md#ai-router): providers and privacy classes
- [Deploy runbook: Gmail](../deploy.md#gmail)
