# Safe refactoring plan

This audit (TAS-257) proposes four changes in priority order. Start with
the gap between accepting an Inbox item and queueing its write. Only the
recovery fix should change behaviour. The other three changes can ship
independently.

## What was checked

The baseline is `origin/main` at `c68b21b`. The review followed writes
from the [app](components/edge.md) through the [hub](components/hub.md)
to SQLite, compared repeated code and checked callers and tests. Coverage
here means cases exercised by existing tests. No line coverage was measured.

All four findings still apply on the local calendar commit `811f7a0` and
the committed tips of `kb/sources` (`8b4534d`), `kb/read-tools` (`5b7298e`),
`kb/write-tools` (`1dce2eb`) and `kb/embedder-eval` (`fe86a18`). The KB
branches split up knowledge code and change `service.rs`. The write branch
also adds a scope in `tokens.rs`. Recheck those functions on the target
branch before editing. Leave knowledge, the operation catalog
([ADR 0012](adr/0012-connection-layer-and-code-mode.md)) and calendar sync
to their own changes.

## 1. Make an Inbox task update recoverable after a stop

In [`service/inbox.rs`](../apps/hub/src/service/inbox.rs), `apply` calls
`mark_done` before `update_task` queues the change. Only `finish` records
the outbox id. A stop before enqueue can leave a done item with no write.
A stop after enqueue can leave the write running without a link back to
the item. In both cases `decided` can answer a retry with `queued` and no
id. This is a risk inferred from the call order. The existing
[`inbox_items_wait_for_a_decision_one_action_each`](../apps/hub/src/service/tests.rs)
repeats a completed update and checks for one PATCH.

1. **Test the interruption first.** In a temporary database, stop after
   `mark_done`, reopen and repeat the decision. Separately stop after
   enqueue and before `finish`. Capture the current item state, outbox
   rows and retry answer. The service tests use an in-memory database,
   so use a temporary file for this case and keep the fake server for sends.
2. **Separate preparation from sending.** In
   [`service.rs`](../apps/hub/src/service.rs), extract the validation and
   construction of `Write::Update` from `update_task`. Keep direct writes
   on `write`. Check unchanged scope, read-only account, title guard and
   idempotency errors before changing transaction boundaries.
3. **Review the recovery fix separately.** Follow `create_task` in the
   Inbox service. Use [`Hub::queue_with`](../apps/hub/src/notion.rs) and
   [`Store::accept_on`](../apps/hub/src/inbox.rs) to commit the edited
   action, actor, state and outbox id together. Keep `write_key`'s principal
   prefix. Move the connector and action check from `service::queue` into
   the transaction for this path, using the supplied connection.
   [`Outbox::enqueue_with`](../crates/store/src/outbox.rs) calls its
   callback even for an existing key. Send only after commit.

After the fix, refusal or a lost race must leave no new write. A stop
before commit must leave the item ready or processing. After commit,
retry must return the same id, with one audit row on success. Exercise
both `accept` and `complete`, a concurrent dismiss and a key collision.
Keep the account check in `decided`. Defer `CreateEvent`, which has a
similar sequence but a different sender. Never replay old done items
solely because their id is missing.

## 2. Share only the file operations of the two offline queues

[`Queue`](../apps/edge/client/src/queue.rs) and
[`WriteQueue`](../apps/edge/client/src/writes.rs) repeat `push`, `remove`
and `list`. Both rename a temporary file, skip failed files and order by
`queued_at`. Their recovery rules differ. A refused capture draft can go
to `review/` under its suggestion id. The
[dashboard](../apps/edge/client/src/dashboard.rs) settles optimistic writes
and tracks the hub's outbox id.

Extend `queue_round_trips_in_order_and_skips_junk` and
`queue_keeps_order_and_sets_aside` with the same restart case for both
queues. Mix two valid entries with a temporary file, malformed JSON and a
valid `.failed.json` file. Check order, original retry keys, repeated
removal and preservation of the failed file. Then extract private file
helpers in `atrium-edge-client`, keeping filenames and JSON unchanged.
Leave both flush loops and refusal handling separate. A common retry
policy could lose the user's edits.

## 3. Share the task lookup without changing what a missing task means

In [`tasks.rs`](../apps/hub/src/tasks.rs), `row` and `Cache::get` repeat
the same lookup by connector, account, container and external id.
`get` reports incompatible JSON as an error. `row`, used by `get_many`
and `apply`, treats it as absent. List reads in `select` warn and skip it.
Calling `row` directly from `get` would hide a decode failure.

First test a valid task, a missing ref and a row whose JSON cannot decode
as a task in an in-memory cache. Assert all three read paths, including
the same external id in a second account. Then share just the SQL in a
private function taking the caller's connection and returning optional
raw JSON. Keep decoding at each caller and retain the transaction in
`apply`. Rerun `a_sync_response_fetched_before_a_hub_write_never_undoes_it`
and `a_sync_updates_the_other_side_of_a_dependency` to guard the write path.

## 4. Remove obsolete dead-code allowances

[`Principal::writable_accounts`](../apps/hub/src/tokens.rs) has three
calls, all in `account_allow_lists`. The same `dead_code` allowance also
covers live helpers `readable_accounts` and `accounts`. The task cache's
`get` still has its M4 allowance even though `service::get_task` calls it.

In one small cleanup, recheck with `git grep -n writable_accounts -- '*.rs'`.
Replace those test calls with direct `Principal::allows` assertions on
`TasksWrite` for a named account, a different account, read-only scope
and wildcard access. Remove the unused wrapper and the four allowances.
Run `account_allow_lists` and `scope_matching` and lint the non-test hub
binary too. Keep the [suggestion migrations](../apps/hub/src/suggestions.rs)
and aliases. Existing databases and capture clients still rely on the
[Inbox transition](adr/0030-inbox-items.md).

## Checking each batch

Use invented fixtures. Run `cargo test -p atrium-hub -p atrium-store` for
the hub changes or `cargo test -p atrium-edge-client` for the queues, then
the [repository checks](../AGENTS.md). Keep each extraction independently
revertible. If it changes a response, a stored format or write ordering,
split that change out for review as with the Inbox recovery fix.
