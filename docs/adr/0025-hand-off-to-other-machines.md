# 0025: Hand off to any machine, through the hub

Status: Accepted (2026-11-11). Builds on [0023](0023-hand-off-to-t3.md)
and [0024](0024-hand-off-amendments.md).

## Context
Hand-off started the thread in the Mac's T3, from the Mac's app only.
Some repositories live only on another PC (the Windows desktop has the
Unity and Unreal projects), some on several machines at once, and the
phone could not hand anything off.

Each T3 project carries its repository's identity (`canonicalKey`, such
as `github.com/gavriktonio/atrium`), so the same repository can be
recognised on every machine without typing its path there. T3 links
machines too, but its CLI can't start a thread on a linked one
(`t3 thread start` has no `--environment`) or list projects. The Atrium
app runs on every desktop anyway, and every device already talks to the
hub.

## Decision
- **Every desktop app is a machine.** Every minute it reports itself to
  the hub (`handoff.machines.report`): its name, OS, the models from its
  `chat.models`, the repositories it has, and when someone last used it
  (keyboard or mouse in the last two minutes). It keeps an id in its data
  folder (`machine-id`). A machine that reported in the last three
  minutes is online. `handoff.machines` lists them, online ones first,
  most recently used first.
- **Repositories are found, not typed.** A machine offers the git
  repositories one and two levels under `handoff.roots` (`~/Projects`;
  on Windows also `~/source/repos`, `C:/Projects`, `D:/Projects`) that T3
  knows as projects (`t3 thread list --project <folder>` answers), once
  per remote, as a repository key: host and path, lower case, without
  scheme, user or `.git`. It looks again every ten minutes.
- **A project names its repository on the hub.** `projects.update` takes
  `repo` and `base`; `projects.list` returns them as `repo`. A
  `handoff.targets` folder from before is handed to the hub once, as its
  repository's key, by the machine that has it, and still wins on that
  machine.
- **The popup picks a machine.** Machine, then agent (that machine's
  models), mode, where (the project's repository when that machine has
  it, or No project), a note. The default is the machine you are on; on a
  phone, the one used last. Offline machines show greyed out.
- **The machine you are on starts at once.** Any other gets a job through
  the hub (`tasks.handoff.request`). Its app hears `handoff.changed`
  (or finds the job within a minute), claims it (`handoff.jobs.claim`;
  only one claim wins), starts the thread as in 0023 and reports
  (`handoff.jobs.finish`): the thread, recorded as the task's thread, or
  the error. The asking device shows a toast when it has. A job nobody
  claims in ten minutes fails, and so does a claimed one that doesn't
  finish in five.
- **The thread records its machine.** `TaskThread.machine` is the
  machine's name; the task pane says where it runs.
- Storage: migration `handoffs/0002_machines` (`handoff_machines`,
  `handoff_repos`, `handoff_jobs`, and `handoffs.machine`). Scopes: a
  task's jobs need `tasks:write` for its account; reports and the job
  list need some `tasks:write`; reading machines needs `tasks:read`.
- The CLI has `atrium handoff machines|start|job` and
  `atrium projects repo <id> <repo> [--base]`.

## Consequences
- The machine must run the Atrium app, paired with the hub, with T3
  installed. Its agent needs the `atrium` CLI and the skill there to read
  the task and mark it done.
- The first message is built on the machine that starts the thread, from
  the hub, as before; its `atrium` commands work on any OS.
- A machine finds a remote-only branch clash only when `t3` reports it,
  as before.
- "Last used" is only as fresh as the last report (a minute).
- T3's own environment links aren't used. Once its CLI can start threads
  on a linked machine, a machine without the Atrium app could be reached
  that way.
