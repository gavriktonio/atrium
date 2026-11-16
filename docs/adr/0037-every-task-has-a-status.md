# 0037: Every task has a status

Status: Accepted (2026-11-16).

## Context
A task could reach Notion without a status: `tasks.create` and
suggestions left it out unless the caller gave one, the app's new-task
sheet sent none for "To do" and relied on Notion's default, and the
capture form and agents' suggestions never set one. Notion's default is
per database and can be empty, so some tasks had no status. The app then
showed them as "To do" while lists and reviews counted them apart. Anton
wants every task to have a status, and agents to pick it, or to ask him
when they are not sure.

## Decision
- **A new task needs a status** where its database has one (its mapping
  writes `status`; nearly every database does). `tasks.create`, accepting
  a suggestion, and `inbox.add` / `suggestions.create` for a known
  database refuse a draft without `status` or `status_option`, before
  anything is queued. The error lists the canonical statuses, points at
  the database's own, and says to ask the user when unsure. A suggestion
  without a database can wait without one; it gets one when it is
  accepted.
- **The Notion connector refuses it too**, when it builds the page, so a
  write that skips the hub's checks (the admin `notion create-task`, an
  entry queued before this change) cannot make a task without one.
- **No change leaves a task without a status.** A status can't be cleared
  through Atrium, and a change to a task that has none (made in Notion)
  must give one; `tasks.update` refuses it otherwise.
- **Agents pick it.** The MCP instructions and tools, the `atrium` skill
  and the CLI's help say to give a status on every create and suggestion,
  and to ask the user when it isn't clear. `suggestions.create` and
  `atrium inbox add task` / `atrium suggest` gain `status` and
  `status_option`.
- **People's own paths default to To do.** The app sends `todo` for a new
  task, a subtask, the capture form and an accepted suggestion without
  one (the sheet's preset status when it has one), and with any change to
  a task that has no status, since it already shows those as To do. A
  capture's suggestion and one made from an email start as `todo`.
- **Review flags the gaps.** `tasks.review` flags an open task with no
  status at all `no_status`; the app's Review lists them under No status.
  A task with a source option the mapping doesn't know still has a status.

## Consequences
- New tasks always carry a status, whoever writes them.
- An agent that leaves the status out gets a clear refusal and asks or
  retries. Clients written before this change get 400s until they send
  one.
- Old tasks without a status show up in Review; the first edit to one, in
  the app or by an agent, gives it one.
- A database whose mapping has no status is unaffected.
