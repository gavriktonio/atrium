# Notion connector

Notion is the source of truth for tasks, projects and meetings
([ADR 0001](../adr/0001-systems-of-record.md)). The connector reads and
writes it through a thin typed client for API `2025-09-03`, discovers
projects and their databases, and maps each task database (and each
calendar database, `entity: events`) to the canonical model with a YAML
mapping.

## At a glance

| | |
|---|---|
| Code | [`connectors/notion`](../../connectors/notion/) ([module reference](../../connectors/notion/README.md)) |
| Track | B (M1) |
| Decisions | [0001](../adr/0001-systems-of-record.md) systems of record |
| Accounts | `personal` and `work`, one integration token each (`token_env`) |
| Status | Discovery, mapping engine, sync and idempotent writes done; AI mapping wizard open |
| Real workspace layout | [Notion structure](../notion-structure.md) |

## How it fits together

```mermaid
flowchart LR
  subgraph notion["Notion workspace"]
    page["top-level project page"] --> sub["sub-pages, toggles, columns"]
    sub --> ds["data sources<br/>(tasks, calendar, projects, other)"]
  end
  client["client.rs<br/>~3 req/s, retries, pagination"]
  disc["discovery.rs<br/>project = top-most page above a database"]
  map["engine.rs: TaskMapper<br/>config/mappings/*.yaml"]
  conn["connector.rs: NotionConnector<br/>TaskSource, TaskSink, ProjectDiscovery"]
  hub["hub: registry, sync, outbox"]
  ds <--> client
  client --> disc --> conn
  client --> map --> conn
  conn <--> hub
```

- **Discovery** climbs from each data source through blocks and sub-pages
  to the top page, which becomes the project. A row of a projects database
  is a project too, merged with a page of the same title. Archive pages and
  trackers are left out ([details](../notion-structure.md#consequences-for-the-connector)).
- **Mappings** are per data source, because property names differ across
  templates (`Task` vs `Name`, `Assign` vs `Assgined to`). Value maps work
  in both directions, so `priority: high` writes `P1` back. The format is
  in [Architecture](../architecture.md#property-mapping), an example in
  [`config/mappings/example.yaml`](../../config/mappings/example.yaml).
- **Calendars** get `entity: events` mappings with `when`, `kind`,
  `attendees`, `location` and a `timezone`; `EventMapper`
  (`engine/events.rs`) reads and writes them ([calendars](calendar.md#notion-calendars)).
- **Sync** reads by `last_edited_time` with an overlap window. A cursor
  cannot see pages that vanish, so `reconcile` diffs a full pass against
  the ids the hub already has.

## Idempotent creates

The outbox may retry a `create_task`, and Notion has no idempotency key of
its own. The connector stores the key in an `atrium_id` rich-text property
when the data source has one, otherwise as an `atrium-key: <key>` marker
paragraph at the end of the page. A create that may have reached Notion is
never repeated blindly: it ends in `NeedsReconciliation` until the page is
found or an operator settles it. The full rules are in the
[connector README](../../connectors/notion/README.md#idempotent-creates).

## Commands

```sh
cargo run -p atrium-notion --bin notion-dev -- introspect personal       # read-only
cargo run -p atrium-notion --bin notion-dev -- draft-mapping <data_source_id> --account personal
atrium-hub notion draft-mapping work <calendar_data_source_id>          # calendars get an events mapping
atrium-hub notion discover personal                                      # on the hub
```

## Related

- [Notion structure](../notion-structure.md): what the two workspaces look like
- [Hub](hub.md): where the connector's reads and writes run
- [Open questions](../open-questions.md): meetings and the shared work calendar
