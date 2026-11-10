# atrium-notion

Notion connector for Atrium (track M1), built on API version `2025-09-03`,
where databases contain data sources and queries go to
`/v1/data_sources/{id}/query`.

| Module | What it does |
|---|---|
| `client` | Thin typed REST client, one per integration token. It paces requests at about 3 per second, waits out `Retry-After` on 429/529, retries 5xx on repeatable requests (not page creation), follows pagination, and maps errors to `atrium_core::Error`. |
| `api` | Typed pages, data sources, databases, blocks, property values and property schemas. Property types it doesn't know become `Other` instead of failing. |
| `schema` | Data source introspection: properties, types and select/status options with their groups. |
| `engine` | `TaskMapper` applies a `config/mappings/*.yaml` mapping in both directions; `engine/props.rs` reads and writes the properties no field is mapped to, and describes them. See its module docs for the rules. |
| `body` | Page bodies as Markdown: which bodies are editable, a strict Markdown dialect in both directions, and the block-by-block edit plan. |
| `content` | Any page's blocks as Markdown for reading (the knowledge base, read-only bodies). |
| `discovery` | Finds projects (the top-most page above a database, or a row of a projects database) and their data sources, and classifies each as tasks, calendar, projects or other. |
| `connector` | `NotionConnector` implements `Connector`, `TaskSource`, `TaskSink` and `ProjectDiscovery`. |
| `draft` | Deterministic mapping YAML skeletons for the mapping wizard. |

## Options

The connector takes `NotionOptions` (YAML) in addition to the accounts in
the hub config:

```yaml
idempotency_property: atrium_id   # rich-text property; default: one named atrium_id / "atrium key"
sync_overlap_secs: 60               # re-read window when polling by last_edited_time
dedupe_window_days: 7               # same-title marker scan window when the store has no record
classify:
  overrides:                         # data source or database id → tasks | calendar | projects | other
    "1f2e...": calendar
  ignore_keywords: ["wish", "order", "email", "income", "time tracking"]
  archive_keywords: ["archive"]       # databases under pages named like this are left out
  sample_rows: 10
```

Values left out keep their defaults, which are listed in `discovery.rs`
and `connector.rs`.

## Idempotent creates

The outbox retries `create_task` with the same key.
- Calls with the same key are serialised in-process.
- An `IdempotencyStore` records `Pending` before sending and `Committed`
  (page id) after.
- The key is also written to Notion: in a rich-text key property if the
  data source has one (exact filter), otherwise as an exact
  `atrium-key: <key>` marker paragraph at the end of the body. Pages from
  before the rename (ADR 0011) are still found by `lifehub_id` properties
  and `lifehub-key:` markers.
- A create that times out, fails with a 5xx after sending, or returns an
  unusable 2xx body is never repeated. If Notion names the saved page
  (`additional_data.committed_resource_id`, or the `id` in the unusable
  body), the key is committed to it before the page is read.
- Otherwise the call fails with `Error::NeedsReconciliation` and the key
  stays `Pending`. Later attempts look for the page (any title, any age
  since the attempt) and keep returning `NeedsReconciliation` while it is
  not found. An operator or the hub settles the key with
  `resolve_pending(target, key, Resolution::{Recreate, Abandon, Committed(page_id)})`.
  There is no time-based auto-recreate.

**The full guarantee needs a durable store.** Pass a SQLite-backed store
with `with_idempotency_store`; the hub will provide one. The default
`MemoryIdempotencyStore` forgets everything on restart. Without a record,
an earlier page is only found by its key property, or by its marker if it
still has the draft's title and was created within `dedupe_window_days`.
A hidden `atrium_id` property removes the title and window dependence.

## Sync and reconciliation

- `task_changes(container, None)` is a full inventory.
- `task_changes` with a cursor returns pages edited since the cursor. It
  cannot see pages that vanish: deleted, unshared or moved.
- `reconcile(container, known_ids)` diffs a full sync against the ids the
  hub already has, and reports missing pages in `removed`.
- `check_pages` reports for each id whether it is live, trashed, gone or
  moved.

## Dev CLI

`notion-dev` is read-only. The token comes from `--token-file`, then the
account's `token_env` in `--config`, then `ATRIUM_NOTION_<ACCOUNT>_TOKEN`.

```sh
cargo run -p atrium-notion --bin notion-dev -- introspect personal [--root <page>] [--json]
cargo run -p atrium-notion --bin notion-dev -- draft-mapping <data_source_id> --account personal
cargo run -p atrium-notion --bin notion-dev -- tasks personal --due-before 2026-11-30 [--include-done]
cargo run -p atrium-notion --bin notion-dev -- changes personal <data_source_id> [--since <cursor>]
```

`tasks` and `changes` read their mappings from `--mappings`, or from
`<config dir>/mappings`.
