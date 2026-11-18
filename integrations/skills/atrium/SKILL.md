---
name: atrium
description: Use the `atrium` CLI for the user's own tasks, deadlines, calendar and meetings, projects, project context and knowledge base (Atrium, their personal hub over Notion and Google Calendar). Trigger when the user mentions a task or to-do, a deadline, a meeting or appointment, their schedule or calendar, "what's on today", adding or updating something in Notion, a project's status or notes, past decisions, plans or notes, checking tasks against meeting notes, before designing or deciding something in one of their projects, or asks you to remember to do something later.
---

# Atrium

Atrium is the user's personal hub. Notion is where tasks, projects and
project meetings live, across a `personal` and a `work` account; personal
appointments are in Google Calendar. Atrium caches them, writes to
Notion through an audited outbox, and keeps a searchable knowledge base of
the Notion pages and databases the user chose. Reach it with
the `atrium` command, run with your shell (bash) tool; don't guess, and don't ask the user to
look things up. It finds its token by itself; don't print or echo it.

## Running it

- It talks to the hub over the network (`http://hermes-live:7410`, on the
  tailnet). If your shell runs in a sandbox without network access (Codex
  does by default), run `atrium` outside the sandbox: request escalated
  permissions for it. The user can allow commands starting with `atrium`
  for good.
- If `atrium` is not on PATH, run the copy next to this skill:
  `scripts/atrium` in the skill's folder (Hermes installs it there).
- Exit codes: 0 ok, 1 bad usage or no token, 2 the hub refused (the reason
  is on stderr, e.g. a read-only account or a missing scope), 3 the hub is
  unreachable (sandbox, tailnet down).

## Commands

```sh
atrium today --format table                    # today's date and time zone, your tasks due today or overdue
atrium projects                                # project ids, database refs (writable or not), each database's statuses, people ids
atrium projects --include-archived             # also the projects the user archived (`archived: true`); lists hide them otherwise
atrium projects archive <id>                   # only when the user asks: hides it on every device (restore <id> undoes it)
atrium database <ref>                          # a database's properties: type, writable or not, options
atrium tasks list --project <id> --format table [--limit 200 --assignee me --text ... --include-done --account work]
atrium tasks review --project <id> --format table   # what needs attention: stale, unassigned, idle, overdue, blocked, unblocked, no status; recently done
atrium tasks get <key>                         # e.g. VOP-42 (a ref, Notion URL or page id also works); with status_option and other properties
atrium tasks body <key> [--markdown]           # the page body (notes, checklists) as Markdown; editable or not, its version
atrium tasks create --title "..." (--project <id> | --database <ref>) (--status todo | --status-option "Backlog") [--due YYYY-MM-DD --priority high --assignee <person> --body "..." | --body-file - --source-link URL --idempotency-key K]
atrium tasks update <key> --expect-title "<part of its title>" [--status done | --status-option "In review" --priority low --due YYYY-MM-DD | --clear-due --title "..." --assignee <person>]
atrium tasks update <key> --set Estimate=3 --set 'Tags=["UX"]' --unset Sprint   # other properties by name
atrium tasks update <key> --append "- [ ] Follow up with Sam"                   # add to the page body
atrium tasks update <key> --body-file body.md --body-version <version>         # replace the body (only if editable)
atrium tasks update <key> --project <id>        # move it (only where its database has project_field)
atrium tasks list --parent <key> [--include-done]   # a parent task's subtasks, in order (also --size quick, --top-level)
atrium tasks create --title "..." --parent <key> --status todo [--size quick]   # a subtask: goes in its parent's database and project
atrium tasks update <key> --size session | --clear-size          # quick (<30 min), session (1-3 h), feature (several sessions)
atrium tasks update <key> --parent <key> | --no-parent           # make it a subtask, or take it out
atrium tasks update <key> --subtasks K1,K2,K3                    # reorder: the whole list, in order
atrium tasks list --project <id> --blocked | --ready              # blocked by an open task, or nothing open blocks it
atrium tasks create --title "..." --project <id> --status todo --blocked-by K1,K2   # it waits until those are done
atrium tasks create --title "..." --project <id> --status todo --blocks K3           # K3 waits for the new task
atrium tasks update <key> --add-blocker K | --remove-blocker K | --no-blockers   # or --blocked-by K1,K2 for the whole list
atrium tasks delete <key> --expect-title "<part of its title>"   # to Notion's trash; prefer --status done or cancelled
atrium inbox add task --title "..." --status todo --body "why" [--project <id> --source-key K]   # a task the user did NOT ask for
atrium inbox add change <key> --due YYYY-MM-DD [--priority high --status done]     # a change they did not ask for
atrium inbox add event --title "..." --calendar <ref> --start ...                  # a calendar entry they did not ask for
atrium inbox list --format table               # what already waits for the user (check before adding)
atrium inbox get <id>                          # an item, with handoff.comment once it is handed off to you
atrium inbox complete <id> --set due=2026-11-24 --set priority=high   # apply an item handed off to you, changed as asked
atrium inbox return <id> --reason "..."        # give it back when you cannot apply it as asked
atrium search <words> [--project <id>]         # background (same as `kb search` without filters)
atrium kb ...                                  # the knowledge base: see below
atrium meetings list [--from YYYY-MM-DD --to YYYY-MM-DD | --days N] [--kind meeting --project <id> --text ...]
atrium calendars                               # calendar refs, writable or not, which fields they take
atrium meetings create --title "..." --calendar <ref> (--start 2026-11-12T14:00:00+01:00 [--end ...] | --date YYYY-MM-DD [--end-date ...]) [--kind meeting --project <id> --location "..." --attendee <person>]
atrium meetings update <ref> [--title ... --start ... --end ... --location ... | --clear-location]
atrium meetings delete <ref>
```

`--format table` prints one tab-separated line per task:

```
id      status       priority  due  assignees   updated     title                  url
VOP-12  in_progress  high      -    ivan-sakal  2026-11-09  Real time multiplayer  https://app.notion.com/p/...
```

- `id` is the task's key: pass it to `tasks get` and `tasks update` as
  is, and only use keys you have seen in output. The table has the
  fields you need (it leaves out the account and exact edit time),
  so don't fetch tasks one by one.
- `-` means empty. `assignees` are person ids, comma-separated; `updated`
  is the last edit. Lines starting with `#` are notes from the CLI: read
  them (more tasks than `--limit`, read-only databases).
- `tasks list` shows open tasks, at most 50 unless you pass `--limit`
  (at most 200). `--include-done` adds done and cancelled ones.
- `--due-before`/`--due-after` leave out every task without a due date,
  which is most of them. Don't filter by date when reviewing a project.
- An empty list means the filters matched nothing, not that the project is
  empty: drop filters before you say so.

Without `--format table` you get the hub's JSON, for `jq` in a pipeline.
A task there looks like this (`assignees` is a list; `due`, `priority`,
`status` and `assignees` are left out when empty):

```json
{"ref": "notion:work:<database>:<id>", "key": "VOP-12", "title": "...", "status": "todo", "priority": "high",
 "due": "2026-11-30", "project": "vopus", "assignees": ["ivan-sakal"], "account": "work",
 "writable": true, "url": "https://...", "updated_at": "2026-11-09T15:12:00Z"}
```

Many changes in one go:

```sh
atrium tasks list --account personal --due-before "$(date +%F)" \
  | jq -r '.tasks[] | select(.writable) | .ref' \
  | xargs -I{} atrium tasks update {} --due 2026-11-13
```

Everything else the hub can do: `atrium ops` lists every operation,
`atrium ops <id>` shows one with its parameters (read it before calling an
operation you have not used), and `atrium call <id> key=value ...
[--body '<json>']` calls it.

## Knowledge base

The knowledge base holds what the user decided, plans and knows: decisions
(ADRs), high-level plans and ambitions, working notes, runbooks and project
pages, in freeform Notion pages and databases the user chose as **knowledge
sources** (a page with all its sub-pages, or a database's rows). Each source
has a **Purpose**: what lives there, and what belongs there.

Consult it before you design or decide something in one of the user's
projects (an earlier decision may settle it, or rule it out), and whenever
they ask for background, history or "what did we decide about ...".

```sh
atrium kb sources --format table               # what lives where: each source's id, state and purpose
atrium kb search <words> [--source <name> --under "Wiki > Infra" --where Status=Accepted --kind row --project <id>] [--format table]
atrium kb get <id> [--section "Costs"] [--markdown]   # one document whole, for reading: Markdown, properties, path, children (to edit a body, read it with `atrium kb body <id>`)
atrium kb list --source <name> [--under <path or id> --parent <id> --where Name=Value --database <id> --top-level] [--offset N --limit N] [--format table]
atrium kb refresh [--document <id> | --source <name>]  # read it from Notion again now, after the user changed it
```

1. Start with `atrium kb sources` to see which sources exist and read their
   Purpose: it tells you where decisions, plans or notes live.
2. Search with filters that fit (`--source`, `--under`, `--where`), or list a
   source or a database's rows (`atrium kb list --source Decisions --where
   Status=Accepted`) when you need all of them, not the best matches.
3. A hit is one section. Read the whole document with `atrium kb get <id>`
   before you rely on it, and follow `children` and `parent` for context.
   `--section` reads one heading; `headings` lists them.
4. Ids (`notion:<account>:<page id>`) go straight back into `kb get`,
   `--under` and `--parent`; Notion URLs and page ids work too.
5. Cite documents to the user by title, linked to their `url`, and say when
   what you found is old (`updated_at`) or contradicts what they now say.
6. If the user just edited a page and you see the old text, run
   `atrium kb refresh --document <id>`; changes otherwise arrive within
   about 5 minutes.

### Writing to the knowledge base

The knowledge base is the user's Notion pages and databases that Atrium
indexes (its sources). You can add to it, carefully:

```sh
atrium kb new --under <source id | document | database> --title "..." [--body "..." | --body-file f.md] [--set Status=Proposed --set 'Tags=["hosting"]'] [--idempotency-key K]
atrium kb append <id> --body "..." | --body-file f.md      # add at the end; nothing is lost
atrium kb body <id> [--markdown]                           # the body for editing: editable or not, its version
atrium kb edit <id> --expect-title "<part of its title>" [--title "..." | --set Name=Value --unset Name | --body-file f.md --body-version <version>]
atrium kb move <id> --under <page source | document> --expect-title "..."
atrium kb delete <id> --expect-title "..." [--with-children]   # to Notion's trash
```

`<id>` is a document id (`notion:<account>:<page id>`), a Notion URL or a
page id. `--under` also takes a source id from `atrium kb sources` (a page
source gets a child page, a database source a row) or a database inside a
source (a row).

- Write when the user asks, or when the work produced something they asked
  to have recorded (a decision, a plan). Read the target source's Purpose
  first and put the document where it belongs. For a database, look at its
  properties and fill them the way its other rows do.
- Something the user did not ask for is only ever a NEW page, never an edit
  of an existing one. Say that you added it and where, with its link.
- Creating and appending need no extra confirmation.
- Before replacing a body, changing a title or properties, or moving a
  document: say exactly what will change and wait for the user's yes in
  this conversation.
- Before deleting: always ask, naming the document by its title, one at a
  time. An earlier or general go-ahead does not count. Never delete in
  bulk; `--with-children` only when the user agreed to lose the sub-pages
  too.
- Never try to get around a refusal from the hub (a wrong `--expect-title`,
  a changed body version, a read-only account, a missing scope): read
  again and report it.
- Replace a body only when `kb body` says `"editable": true`, from its
  `markdown`, passing its `version`. Bodies are the same Notion-flavored
  Markdown as task bodies.
- Database schemas, the list of sources and bulk deletes are not yours to
  change: the hub offers no way to, and the user does them in Notion.

## Checking tasks against notes

When the user shares meeting notes, a summary or a plan and asks which tasks
need updating or are out of date:

1. Find the project id with `atrium projects`, unless it is obvious.
2. `atrium tasks list --project <id> --format table --limit 200` for the
   open tasks, and `atrium tasks review --project <id> --format table`
   for what needs attention and what was finished recently.
3. For each decision, finished item and next step in the notes, find the
   task it belongs to by title. Say what should change: status, assignee,
   priority, title, or that it needs a new task. Check the recently done
   tasks: a task the notes still treat as open may already be closed.
4. Then report the review's warnings, even for tasks the notes don't
   mention, and add what it can't see: likely duplicates and priorities
   that contradict the notes.
5. Report by task, with its linked title and the reason. Don't change anything until
   the user says which changes to make.

## What to do when

| The user... | Do |
|---|---|
| asks what's on today or this week | `atrium today`, or `atrium tasks list --assignee me --due-before <date> --format table` |
| wants to find a task | `atrium tasks list --text ... --format table` |
| asks what's stale or needs attention in a project | `atrium tasks review --project <id> --format table` |
| asks you to add a task | `atrium projects` if the target is unclear, then `atrium tasks create` |
| asks you to change or finish a task | `atrium tasks update <id>` |
| asks you to move a task to another project | `atrium tasks update <id> --project <id>` |
| asks you to delete a task (not just finish it) | `atrium tasks delete <id> --expect-title "..."` |
| wants a task's notes or details, or asks you to add to them | `atrium tasks body <id>`; `atrium tasks update <id> --append "..."` |
| didn't ask, but you noticed a follow-up, a TODO, an action item, a task to change or a meeting to set up | `atrium inbox add task`, `change` or `event`: one item each |
| handed an inbox item off to you | `atrium inbox get <id>`, then `atrium inbox complete <id>` with the changes in its comment, or `atrium inbox return` |
| asks you to process a meeting note | one `atrium inbox add ... --source-key note:<note_id> --quote "..."` per action, then `atrium inbox complete <id>` with no changes |
| wants background on a project, or what was decided | `atrium kb sources`, `atrium kb search`, then `atrium kb get <id>` |
| asks you to record a decision, a plan or notes in the knowledge base | `atrium kb sources` for the right Purpose, then `atrium kb new` (edits and deletes: ask first) |
| is about to design or decide something in a project | `atrium kb search` for earlier decisions and plans first |
| asks what's on their calendar, or when something is | `atrium meetings list` (add `--text`, `--days`) |
| asks you to schedule, move or cancel something | `atrium calendars` for the calendar, then `atrium meetings create`, `update` or `delete` |

- The user asking for a task is the confirmation. Don't ask again unless the
  project or database is genuinely ambiguous.
- Never write something the user did not ask for. Add it to their Inbox
  instead (`atrium inbox add`), where they accept, hand off or dismiss
  it in the Atrium app. One item is one action: notes that call for three
  things make three items. Give items from the same source (an email, a
  conversation, a document) the same `--source-key` so they show
  together.
- An item handed off to you comes with what the user wants changed
  (`handoff.comment`). Apply exactly that with `atrium inbox complete`,
  and nothing else; if you can't, `atrium inbox return` with the reason.
  Never accept, dismiss or snooze items: those are the user's.
- A meeting note handed to you is processed, not applied: add one item per
  action the meeting asks of the user, with the note's `--source-key`
  (`note:<note_id>`) and `--quote` with the passage of the summary it
  comes from, word for word, checking existing tasks first so a change isn't a
  duplicate. Then `atrium inbox complete <id>` ticks it processed. Pushing
  the summary to Notion is the user's step.

## Rules

- Tasks are deadlines, not schedules: set `--due` only when there is a real
  date. Dates are `YYYY-MM-DD`; resolve relative dates ("Friday") against
  `atrium today`.
- When you change a task you picked from a list, pass `--expect-title`
  with a few words of its title. If the key was copied from the wrong row
  the hub refuses (exit 2) and changes nothing; check the list again.
- Talking to the user, name a task by its title, linked to its Notion
  page (`url`): [Real time multiplayer](https://app.notion.com/p/...),
  not "VOP-12". Keys are for the `atrium` commands; the user doesn't
  read them.
- Pass keys and refs back unchanged, meeting and calendar refs too. Use
  person and project ids from `atrium projects`, not display names.
- Calendar entries: give times as RFC 3339 with the user's offset (from the
  `timezone` that `atrium today` returns), or `--date` for all-day ones.
  Project meetings go in the project's Notion calendar, personal
  appointments in the Google calendar. Nobody is invited. Only entries with
  `writable: true` can be changed (not other people's invitations); an
  entry with `repeats: true` changes for that occurrence only. Set `--kind`, `--project`, `--attendee` and
  `--location` only when `atrium calendars` lists them in the calendar's
  `fields`.
- Recurring meetings: an entry with a `series` is one occurrence of a row
  in the Recurring events database in Notion. A meeting that should repeat,
  or a change to every future occurrence, is made on that row in Notion,
  not with `atrium meetings`; say so. Other people's calendars are fed
  from the Calendar connections database (`atrium calendars` lists them
  under `connections`).
- Read-only databases refuse writes (exit 2): say so and offer an inbox
  item or a writable database instead.
- A write can answer `"status": "queued"`: the hub will retry it. Tell the
  user it is queued, not that it failed. When you retry a write yourself,
  pass the same `--idempotency-key` so nothing is written twice.
- Pass `--source-link` when the task came from somewhere: a PR, an issue,
  a document URL.
- Every task has a status. Give one whenever you create a task or add one
  to the Inbox: `--status todo` for something not started yet,
  `in_progress`, `blocked`, `done` or `cancelled` when that is what it is,
  or `--status-option` with one of the database's own. Pick it from what
  the user said; if it isn't clear (is it started? waiting on someone?),
  ask them rather than guess. The hub refuses a task without one (exit 2).
- A task made in Notion may have no status: `tasks review` flags it
  `no_status`, and any change to it must give one too (`--status`), so ask
  the user which when you can't tell. Offer to set the missing ones when
  you review a project.
- Statuses: a database's own options (`In review`, `Waiting`) are in
  `atrium projects` under `statuses`. Use `--status-option` with one of
  them when the user names it, `--status` for the plain meaning (`done`).
- Other properties: read them with `tasks get`, check `atrium database
  <ref>` for which are `writable` and their options before you `--set`
  one, and only use option names listed there.
- Sizes and subtasks: where a database has `size_field` and
  `subtask_field` (`atrium projects`), a task has a `size` (its own effort,
  not whether it has subtasks) and Notion sub-items. A parent task lists
  its `subtasks` in order (done ones too), its `progress` (`done` of
  `total` over the whole tree) and its `next` subtask. Size new tasks when
  it is clear; split a big task into subtasks with `--parent`.
  `--subtasks` replaces the whole list, so give every subtask that stays.
- Dependencies: where a database has `dependency_field`, a task can be
  blocked by other tasks in its database. Every task lists `blocked_by`
  and `blocking`, and `blocked` is true while one of its blockers is open.
  When the user says one task depends on, waits for or needs another
  first, use `--blocked-by` or `--add-blocker`, not a parent and not a
  note. A loop is refused. `blocked` is not the status: don't set a
  status to blocked because of it.
- Hand-offs: a task the user handed off to an agent in T3 has a `thread`
  (its `link` opens the thread, `machine` says where it runs). If you are
  that agent, follow the first message: ask before you mark the task
  done. When the user asks you to hand a task off: `atrium handoff
  machines`, then `atrium handoff start <key> --machine <label> [--model
  --mode plan|do|research --note "..." --wait]`.
- Bodies: to add notes, use `--append`; it never loses anything. Replace a
  body only when `tasks body` says `"editable": true`. Then edit its
  `markdown`, and pass its `version` as `--body-version`. If the hub
  refuses because the body changed, read it again.
- Bodies are Notion-flavored Markdown: besides headings, lists and `- [ ]`
  to-dos, `<toggle>` and `<callout icon="💡">` (the title, a blank line,
  the blocks inside, the closing tag), pipe tables, `$$` lines around an
  equation, `<u>`, `<span color="red">`, and mentions (`<mention url=...>`,
  `<date start="YYYY-MM-DD" />`). Keep tags you did not write as they are.
- Keep titles short and imperative ("Profile the shader cache on the Quest
  build"). Put detail in `--body`.
- Don't paste task lists wholesale; summarise what matters for the question.
- If `atrium` is not installed but an `atrium` MCP server is connected, its
  tools do the same (`today`, `list_tasks`, `create_task`, `inbox_add`,
  `inbox_complete`, `create_knowledge_page`, ...).
