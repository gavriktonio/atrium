# Time tracking

The hub mirrors Toggl Track into three Notion databases every 30 minutes
([ADR 0026](../adr/0026-time-tracking-from-toggl.md)). Time is tracked in
Toggl, and Notion holds the copy that formulas, rollups and views build on:
hours per project, pay, and Day, Week and Month summaries. Hermes ran this
job until M7.

## At a glance

| | |
|---|---|
| Code | [`connectors/toggl`](../../connectors/toggl/) (`atrium-toggl`), [`apps/hub/src/time_tracking.rs`](../../apps/hub/src/time_tracking.rs), [`apps/hub/src/time_tracking/plan.rs`](../../apps/hub/src/time_tracking/plan.rs) |
| Track | M7 (migrate from Hermes) |
| Decisions | [0004](../adr/0004-hermes-and-external-surfaces.md) Hermes, [0026](../adr/0026-time-tracking-from-toggl.md) time tracking from Toggl |
| Operations | none yet; `time_entries.*` next (TAS-229) |
| Status | Live since 2026-11-11; Hermes's Toggl jobs are off |

## How a run works

```mermaid
flowchart LR
  toggl["Toggl Track<br/>/me/time_entries"] -- "changed since the cursor<br/>+ started in the last 14 days<br/>(30 once a week)" --> plan
  notion[("Notion: Entries,<br/>Projects, Summaries")] -- "read whole" --> plan
  plan["plan.rs<br/>what differs"] --> outbox[("outbox<br/>notion-time:personal")]
  outbox -- "sent in the same run,<br/>audit log" --> notion
  plan --> mirror[("time_entries<br/>mirror")]
```

1. Read the workspace, its projects and clients, the entries changed since
   the cursor (deletions included), and the entries that started in the
   window. When the same entry is in both, its latest change wins.
2. Read the three databases whole, 100 rows at a time and only the
   properties the plan compares (`filter_properties`). Summary rows carry
   rollups that list every entry of their project. Reading them in full
   took a gigabyte of memory, and the hub's limit is 200 MB; read this way,
   a run peaks under 40 MB.
3. Plan the writes ([`plan.rs`](../../apps/hub/src/time_tracking/plan.rs)):
   - **Entries**, keyed by `Toggl Entry ID`. A new entry creates a row, a
     changed one updates its row, a deleted one archives it, and a running
     timer waits until it stops. The name is `day — project — description`.
     `Date` is the local day the entry started in `hub.timezone`, and `Time`
     is the UTC start and stop.
   - **Projects**: entry count, first and last day, client, Toggl id,
     `Billable Default` and `Active`, from the entry rows that link to the
     project.
   - **Summaries**, keyed by project page, period type and period start:
     Day, ISO Week (Monday to Sunday) and Month, with `Entries Count`.
   - A row is written only when a value differs (date-times compare in UTC
     to the minute). `Last Synced At` goes along with a change, never on
     its own.
4. Queue the writes in the outbox and send them. A write that fails is
   given up and planned again by the next run. Creates first look for an
   existing row with the same key.
5. Save the entries as they now stand in `time_entries`, and move the
   cursor (to the newest change minus 10 minutes) once every write has been
   sent.

## Config

```yaml
time_tracking:
  toggl_token_env: ATRIUM_TOGGL_TOKEN
  workspace: 1234567          # the Toggl workspace id
  notion_account: personal    # must be writable
  entries: <database id>      # Time Tracking Entries
  projects: <database id>     # Time Tracking Projects
  summaries: <database id>    # Time Tracking Summaries
  # window_days: 14
  # weekly_days: 30           # at most 89: Toggl serves three months
```

The ids can be database ids from Notion URLs; the hub looks up their data
sources. The token comes from Toggl's Profile settings.

## Running it

```sh
atrium-hub time sync --dry-run     # what a run would write, nothing sent
atrium-hub time sync --days 60     # one run now, 60 days back
atrium-hub time status             # the last run, the cursor, entries per project
```

On the VPS these run as `atrium` with the secrets
([runbook](../deploy.md#time-tracking)). The service logs one
`time tracking synced` line per run. It warns about Toggl projects that
have no row in the projects database, because their entries get no project
link and no summaries until you add one (title = the Toggl project name).
