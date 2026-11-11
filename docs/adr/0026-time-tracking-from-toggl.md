# 0026: Time tracking from Toggl, in the hub

Status: Accepted (2026-11-11), builds on 0004

## Context

ADR 0004 moved Hermes's Toggl → Notion time-tracking sync and its Notion
Tasks webhook relay into Atrium. Hermes ran the sync as Python scripts
every 30 minutes. It wrote three Notion databases: *Time Tracking Entries*
(one row per Toggl entry), *Time Tracking Projects* (per-project metadata
that Notion formulas use for hours and pay) and *Time Tracking Summaries*
(Day, Week and Month rows per project). A second job compared 30 days of
totals every Monday and warned on Discord, because an earlier sync had
missed entries without an error.

The relay only forwarded tasks delegated to Crisp. That property is gone
and the relay was already off, so it is not moved (TAS-220). The hub keeps
polling Notion and needs no public ingress.

## Decision

- A read-only Toggl connector (`connectors/toggl`) and a hub job
  (`apps/hub/src/time_tracking.rs`) replace the scripts, with the same rules:
  the same properties, the same keys and the same names. A dry run against
  the real databases planned no writes, so the switch changed no rows.
- Every 30 minutes a run reads two sets of entries from Toggl: those changed
  since the last run (deletions included, through a cursor kept in the hub),
  and those that started in the last 14 days. Once a week it reads 30 days
  back instead. That weekly pass **fixes** gaps rather than only reporting
  them, and it replaces the Monday check. Toggl serves at most three months,
  so both reads are limited to 89 days.
- A run reads the three databases whole (about 22 requests for 1,400
  entries and 600 summaries). It asks only for the properties it compares,
  because rollups make full rows huge, and it writes only the values that
  differ. Date-times compare in UTC
  to the minute, and an entry's day is its local start day in
  `hub.timezone`.
- Writes go through the outbox (`notion-time:<account>`) and the audit log,
  and are sent before the run ends. A write that fails is given up: the next
  run reads Notion again and plans it anew, and a new run cancels whatever
  an earlier one left queued. A row is only created after a lookup by its
  key (Toggl id, or project, period and start), so a create that Notion
  saved but did not confirm is not duplicated.
- The entries as they now stand are kept in `time_entries`, for the
  `time_entries.*` operations (TAS-229).
- `time_tracking` in the hub config names the Toggl token's env var, the
  workspace, the Notion account and the three databases.

## Consequences

- Atrium and Hermes use the same Toggl token. Atrium's Notion integration is
  the one Hermes used, so it can already see the three databases.
- A Toggl project without a row in the projects database gets no project
  link and no summaries, as before. A run lists those projects in its status
  and logs; Atrium does not create project rows.
- A summary whose period lost all its entries keeps its last count, as
  before.
- `atrium-hub time sync --dry-run` shows what a run would write, and
  `atrium-hub time status` shows the last run.
