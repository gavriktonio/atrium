# 0025: Hand off to another machine

Status: Proposed (2026-11-11). Builds on [0023](0023-hand-off-to-t3.md)
and [0024](0024-hand-off-amendments.md).

## Context
Hand-off starts the thread in this Mac's T3. Some repositories live only
on another PC (the Windows desktop has the Unity projects), and some live
on several machines at once. T3 already links machines: `t3 environment
list --json` shows each linked environment (id, label, reachable or not),
and T3's server can list projects and start threads in a linked one. Each
T3 project carries its repository's identity (`canonicalKey`, such as
`github.com/gavriktonio/atrium`), so the same repository can be
recognised on every machine without typing its path there.

The `t3` CLI can't do this yet: `thread start` and `project` have no
`--environment` flag, and there is no `project list --json`.

## Decision
- **Map a project to a repository, not a folder.** `handoff.targets`
  entries take `repo` (a T3 `canonicalKey`) in place of `path`; `path`
  stays for a folder that isn't a git repository, and for this Mac only.

  ```yaml
  handoff:
    targets:
      - { project: atrium, repo: github.com/gavriktonio/atrium, base: main }
      - { project: vopus,  repo: dev.azure.com/transrealities/vopus/_git/vopus, base: develop }
      - { project: garden, path: ~/Projects/garden, base: main }
  ```
- **Where it can run is worked out when the popup opens.** The app asks
  this Mac's T3 and every reachable linked environment for its projects
  (cached for a few minutes) and keeps the ones whose `canonicalKey`
  matches. Each match is a place: *machine · folder*. Every machine also
  offers its own *No project*.
- **The Where row becomes a picker** when there is more than one place,
  or when the only matches are on other machines:

  ```
  Where   [● This Mac · ~/Projects/atrium] [DESKTOP-2TMRBUG · D:\Work\atrium] [No project ▾]
          a new worktree from main
  ```

  The default is the place last used for that project, else this Mac's
  match, else the first reachable one, else No project on this Mac. A
  machine that doesn't answer shows greyed out with *offline*. With one
  place the row stays the plain text it is today.
- **Settings shows the matches.** Next to each target, Settings → Hand
  off to T3 lists the machines where T3 has that repository, so a
  missing `t3 project add` on a machine is visible before a hand-off.
  Picking a repository is a list of the keys T3 knows, not typing.
- **Starting elsewhere goes through T3's link.** The app runs
  `t3 thread start --environment <id> <project-id> - …` with the same
  model, title, worktree and branch. The model must exist on that
  machine; if T3 refuses it, the popup shows the error.
- **Branches on another machine.** The app can't read that repository's
  branches, so it skips the hub's recorded branch and retries once with
  the next suffix when T3 reports a clash.
- **The hub records the machine.** `HandoffRequest` and `TaskThread`
  gain `machine` (the environment's label), additive in `crates/core`;
  the task pane shows *Open in T3 · DESKTOP-2TMRBUG*. The link opens the
  thread from any device as before.
- **The remembered place is per Mac**, in `edge.yaml`
  (`handoff.last: { atrium: <environment id> }`), written when a
  hand-off starts.

## Consequences
- Needs T3 changes first: `--environment` on `thread start` and
  `thread show`, and `t3 project list --environment <id> --json`. Until
  they exist, only this Mac's places can be picked; the design falls back
  to that without changes.
- The agent on the other machine needs the `atrium` CLI, its token and
  the skill there, or it can't read the task, append decisions or mark
  it done. The popup can't check this; [Hand off to T3](../handoff.md)
  gets a setup step per machine.
- The first message's paths and shell examples are the Mac's; the
  commands it gives (`atrium tasks …`) work on any OS.
- A path-only target stays this-Mac-only; moving it to `repo` makes it
  portable.
- Handing off from the phone is still out of scope: the popup needs a
  Mac's `t3`. Running hand-offs through the hub would allow it later.
