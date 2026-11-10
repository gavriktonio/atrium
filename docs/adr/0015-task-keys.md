# 0015: Task keys

Status: Accepted (2026-11-10). Builds on [0012](0012-connection-layer-and-code-mode.md).

## Context
A task's ref, `notion:<account>:<database>:<page>`, is about 90
characters. Agents read task lists and pass refs back to `tasks get` and
`tasks update`, so refs dominate their context: a 170-task table is 17.5k
tokens with refs and 5.2k without. The first fix was client-side short ids
in the CLI (the last 8 hex characters of the page id, mapped in
`~/.cache/atrium/refs.tsv`). It cut the table to 6.6k tokens, but a review
found the cache could lose entries under concurrent writers, treat an
unreadable file as empty, and disagree between machines and sandboxes.
A local model also mistyped those hex ids during a benchmark.

We tested id styles on Gemma 4 26B and Qwen 3.8 27B with the real 170-task
table: looking up 12 ids, and with thinking on, writing update commands for
8 named tasks. Per-database keys (`VOP-42`), a global number with a check
digit (`T1037`) and 8-hex ids were all copied without a typo. Word pairs
(`amber-heron`) and full refs were not. With thinking on, models spent the
fewest tokens on `VOP-42` keys; a check digit added 37% on Gemma. The only
errors that landed on a real but wrong task were similar-title mix-ups, a
correct key copied from the wrong row, which no check digit can catch.

Fable and Opus were consulted on the design in three rounds.

## Decision
- **Format.** Every task gets a key `<PREFIX>-<n>`: a prefix per database
  and a number counting up from 1 per database, never reused. No check
  digit.
- **The hub assigns and resolves keys.** They live in the hub's database, in
  tables the task cache never deletes from (`task_keys`,
  `task_key_spaces`, `task_key_prefixes`). Every client and machine sees the
  same keys, and there is no client-side state.
- **Order.** A database is numbered at the end of its first full sync pass,
  oldest task first by Notion's `created_time`. Later tasks get the next
  number when they first reach the cache, from sync or from the hub's own
  writes. Until then `key` is absent and clients show refs.
- **Stability.** A key survives edits, project moves, a full resync and an
  unmapped then remapped database. A deleted task keeps its key, which then
  answers "no longer in Notion" with the task's last title.
- **Prefix.** A mapping may set `key_prefix` (1–6 letters). Otherwise the
  hub derives one from the database's name (its first 3, 4, 5 or 6 letters,
  then the first 3 plus B, C, …) and keeps it, even if the name changes. A
  replaced prefix stays an alias of its database for good. An invalid or
  taken `key_prefix` is logged, and the current prefix kept.
- **Resolution.** Wherever an operation takes a ref, it also takes a key
  (any case, an optional `-` or leading `#`), a Notion page URL or a page
  id. Refs stay the identity: the outbox, audit log, events and suggestions
  keep full refs. A key in an account the caller cannot read answers like
  an unknown one. An unknown prefix gets a "did you mean" over prefixes;
  numbers are never guessed.
- **Guard.** `tasks.update` takes an optional `expect_title`. The hub
  refuses the change, before anything is queued, unless the task's title
  contains it. Agents pass it when they update tasks picked from a list.

## Consequences
- `TaskItem.key`, `DatabaseInfo.key_prefix`, `UpdateTaskRequest.expect_title`,
  `Task.created_at` and the mapping's `key_prefix` are additive. Hubs and
  clients of either age keep working: the CLI shows refs when a hub sends
  no keys.
- The CLI's `refs.tsv` and its short ids are gone.
- Keys are not visible in Notion. The app should show them, so the human
  and the agents use the same names (a follow-up).
- Restoring an older backup can give tasks created since the backup
  different numbers than they had, so an old key could name another task.
  The restore runbook says so.
- A task moved to another database is a new task there, with a new key.
