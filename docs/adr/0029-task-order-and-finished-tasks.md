# 0029: Task order and finished tasks

Status: Accepted (2026-11-14). Amends [0022](0022-task-sizes-and-subtasks.md).

## Context
Two things in the app's task lists got in the way:

- A project page put its open parent tasks first, in a "With subtasks"
  group (0022), above In progress and To do. Whether a task has subtasks
  says nothing about what to do next, so a low-priority parent sat above
  a high-priority task in progress.
- Finished tasks took up room where you plan: a "Recently done" panel on
  every project page without people, finished subtasks interleaved with
  open ones in the pane, Review's done list open at full length. Yet you
  still want to see what you finished today, and to find a finished task
  when you look for it.

The personal Tasks v2 database has three to-do statuses: `Inbox`, `Next`
and `Someday`. Atrium maps them all to `todo`, so To do mixed them.

## Decision

### Order
- No "With subtasks" group. A parent task sits in its status group like
  any other task.
- Each group of a list, and each column of the board, follows the
  Display menu's sort (priority, then last edited, by default).
- To do puts the tasks whose status option is `Next` first and `Someday`
  last, each part in that sort. The names are matched, case aside; a
  database with neither (the work ones) keeps plain priority order.

### Finished tasks
- **Lists** (Tasks, a project's list): one Done group at the end, whatever
  the grouping, with the tasks finished in the last 14 days, most recent
  first. It is folded unless the list is searched or filtered by status
  Done. A search also finds older finished tasks the app holds. No
  separate "show completed" setting.
- **The board** keeps its Done column (last 14 days).
- **Today**: Done today is open.
- **Review**: Recently done is folded until opened.
- **A project page** shows Up next (its first five to-dos, in the To do
  order) where it showed recently done tasks. The Done count stays and
  opens the finished tasks.
- **The pane**: open subtasks in their order, then one "n done" line that
  unfolds the finished ones, at every depth.
- Finished rows, cards and subtasks are struck through and dimmed; hover
  or selection brings them back up.

## Consequences
- The order is worked out in the app only (`todoRank` and `byTodo` in
  `ui/app/model.js`); the hub's `tasks.list` order is unchanged.
- A status option renamed in Notion (say `Next` to `Up next`) drops out
  of the Next-first order until the name matches again.
- Finished tasks no longer leave a list grouped by project, priority or
  person when you finish them; they move to its Done group.
