# 0033: Email classification

Status: Accepted (2026-11-14). Builds on [0003](0003-ai-policy.md),
[0008](0008-subscription-fallback-and-portable-embeddings.md) and
[0030](0030-inbox-items.md).

## Context
Email (M8) turns both mailboxes into inbox items, one per action an email
asks for, with everything else in the Skipped log (ADR 0030). Anton asked
for classification by a local model only, on the Mac, and for a design
that doesn't start a heavy language model for every email. Personal Gmail
is read on the hub; work mail is read from Apple Mail's store on the Mac,
and its bodies must not leave it.

A report compared five designs with timings measured on the Mac (one
prompt to Qwen 27b; a tuned 0.6B classifier served by Ollama; rules, an
embedding scorer and models only when needed; an encoder classifier in
Atrium; sorting obvious Gmail on the VPS). On a test email with three
asks, every model sorted correctly, but only the 27b extracted all three
items with the right kinds, and it was barely slower than the 9b. Anton
chose the third design on 2026-11-14 (the decisions are in the task
"Email (M8)").

## Decision

### One pipeline, four steps
A shared library (`atrium_ai::email`) runs the same steps for both
mailboxes:

1. **Rules**, no model: one-click unsubscribe (`List-Unsubscribe-Post`),
   `Precedence: bulk|list|junk`, `Auto-Submitted`, calendar replies, Gmail's
   `SPAM`, Promotions and Social labels, and Apple Mail's own categories
   for work mail (Promotions, Transactions, Updates; never what Apple marks
   urgent). A match is skipped with its reason.
2. **Scorer**: the sender, subject and the start of the body embedded with
   `qwen3-embedding:0.6b` (the knowledge base's model, here only from the
   Mac's Ollama), then a multinomial logistic-regression head over the
   eleven labels below. The chance it needs you is the sum of the four
   actionable labels: under 0.25 it is skipped, over 0.75 it goes straight
   to extraction. Until the head is trained and has passed its held-out
   check, every email goes to step 3.
3. **Triage** for what the scorer isn't sure of: `qwen3.5:4b`, or the
   extractor when it is already loaded. It answers one label and a reason.
4. **Extraction** for actionable mail only: `qwen3.8:27b` with the projects,
   people and candidate open tasks. It answers zero or more items; none
   means the email is skipped as `fyi`.

Small models stay loaded 60 seconds, the extractor 10 minutes, so a batch
loads each model once and the Nemotron adapter is not blocked for long.
Both model steps are `local-only`: they never fall back to the cloud.

### Labels
- Actionable: `ask` (do something), `reply` (a reply is owed), `meeting`
  (schedule or confirm a time), `task_change` (a known task's deadline or
  status).
- Skipped: `newsletter`, `promotion`, `receipt`, `notification`, `fyi`,
  `calendar_echo`, `spam`.

Items map to ADR 0030's actions: `ask` and `reply` create a task ("Reply
to X about Y"), `meeting` creates a calendar entry when the email names a
time and the mailbox has a writable calendar (else a task "Schedule …"),
`task_change` changes the task it names (else a task).

### Learning from decisions
Each email's embedding and labels are kept. The head is refit at most
once a day (and when twenty new labels came in), in Rust, from: rule and
model answers (weight 1); "Make an item" from the Skipped log (`ask`,
weight 5); items accepted or completed (their label, weight 5); and emails
whose items were all dismissed (`fyi`, weight 2). The newest fifth of the
corrections is held out; a new head replaces the old one only if it is not
worse on them. As the head improves, fewer emails reach step 3.

### Where it runs
- **Gmail** on the hub: each new message's `email.classify` job (it waits
  for the Mac in `local_jobs`) runs the pipeline against the Mac's Ollama,
  adds the items and logs the skips. The hub keeps the embeddings and the
  head for Gmail.
- **Work mail** in the Atrium app on the Mac: a watcher reads new mail of
  the chosen Apple Mail account every minute (`docs/apple-mail-probe.md`),
  runs the pipeline against the Mac's Ollama, and sends only the items
  (title, sender, date, a one-line reason) and, for skipped mail, the
  sender, subject and date. No passage of the body goes to the hub. The
  app keeps the embeddings and the head for work mail on the Mac.

### The reusable endpoint
`POST /v1/email/classify` takes one email and answers the decision and
the items, without storing anything: on the hub (operation
`email.classify`, scope `inbox:add`) and in the Atrium app on the Mac at
`http://127.0.0.1:7412/v1/email/classify`. The app's endpoint listens on
loopback without a token, like Ollama; binding it to the tailnet is a
setting. There is no Ollama model alias: the pipeline is more than one
prompt.

### Later
Sorting obvious Gmail on the VPS while the Mac is off, with rules and a
tiny static embedding model, once this has run for a few weeks.

## Consequences
- Most email is decided in milliseconds by rules and the scorer; the 27b
  only sees mail already known to need you.
- Day one costs more model calls (every non-bulk email goes to the 4b)
  until the head has learned from a few weeks of decisions.
- Two heads learn separately, one per mailbox, so work mail's embeddings
  stay on the Mac.
- The endpoint speaks Atrium's format, not Ollama's: other tools call
  Atrium.
- Prompts and the eval set live in the repo (`crates/ai/prompts/email_*`,
  `crates/ai/evals/email/`); changing a prompt means a new version.
