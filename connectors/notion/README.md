# lifehub-notion

Notion connector for lifehub (track M1), built on API version `2025-09-03`,
where databases contain data sources and queries go to
`/v1/data_sources/{id}/query`.

| Module | What it does |
|---|---|
| `client` | Thin typed REST client, one per integration token. It paces requests at about 3 per second, waits out `Retry-After` on 429/529, retries 5xx on repeatable requests (not page creation), follows pagination, and maps errors to `lifehub_core::Error`. |
| `api` | Typed pages, data sources, databases, blocks, property values and property schemas. Property types it doesn't know become `Other` instead of failing. |
| `schema` | Data source introspection: properties, types and select/status options with their groups. |
| `engine` | `TaskMapper` applies a `config/mappings/*.yaml` mapping in both directions. See its module docs for the rules. |
| `discovery` | Finds projects (the top-most page above a database, or a row of a projects database) and their data sources, and classifies each as tasks, calendar, projects or other. |
| `connector` | `NotionConnector` implements `Connector`, `TaskSource`, `TaskSink` and `ProjectDiscovery`. |
| `draft` | Deterministic mapping YAML skeletons for the mapping wizard. |

## Options

The connector takes `NotionOptions` (YAML) in addition to the accounts in
the hub config:

```yaml
idempotency_property: lifehub_id   # rich-text property; default: one named lifehub_id / "lifehub key"
sync_overlap_secs: 60               # re-read window when polling by last_edited_time
dedupe_window_days: 7               # same-title marker scan window when the store has no record
reconcile_after_secs: 600           # after an ambiguous create, refuse to create again this long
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
  (page id) after. The hub should pass a SQLite-backed store with
  `with_idempotency_store`; the default `MemoryIdempotencyStore` forgets on
  restart.
- The key is also written to Notion: in a rich-text key property if the
  data source has one (exact filter), otherwise as an exact
  `lifehub-key: <key>` marker paragraph at the end of the body. The marker
  scan follows every result page. After an ambiguous attempt it checks all
  pages created since that attempt, whatever their title.
- A create that times out or fails with a 5xx after sending is never
  repeated on the spot. If Notion reports
  `additional_data.committed_resource_id`, that page is returned.
  Otherwise the call fails with `Error::NeedsReconciliation`. Later
  attempts look again and only create once `reconcile_after_secs` have
  passed without the page appearing.

A hidden `lifehub_id` property is the cheaper fallback.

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
account's `token_env` in `--config`, then `LIFEHUB_NOTION_<ACCOUNT>_TOKEN`.

```sh
cargo run -p lifehub-notion --bin notion-dev -- introspect personal [--root <page>] [--json]
cargo run -p lifehub-notion --bin notion-dev -- draft-mapping <data_source_id> --account personal
cargo run -p lifehub-notion --bin notion-dev -- tasks personal --due-before 2026-11-30 [--include-done]
cargo run -p lifehub-notion --bin notion-dev -- changes personal <data_source_id> [--since <cursor>]
```

`tasks` and `changes` read their mappings from `--mappings`, or from
`<config dir>/mappings`.
