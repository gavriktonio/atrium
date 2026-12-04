# Discord bot

The work Discord bot lets anyone in the team's server ask Atrium about the
work tasks, projects and meetings, and change them, in plain words. It is
an agent on the owner's ChatGPT subscription (a Codex app-server, with none
of Codex's own tools) whose one tool, `atrium`, the bot runs: the `atrium`
CLI with a hub token that reaches only the work account
([ADR 0040](../adr/0040-work-discord-bot.md)). In the owner's own DM, and
only there, it uses a second token that reaches every account
([ADR 0043](../adr/0043-owner-dm-access.md)).

## At a glance

| | |
|---|---|
| Code | [`apps/discord`](../../apps/discord/) (`atrium-discord`) |
| Track | Surfaces (later work, after M4) |
| Decisions | [0004](../adr/0004-hermes-and-external-surfaces.md) outside-facing surfaces, [0008](../adr/0008-subscription-fallback-and-portable-embeddings.md) Codex on the subscription, [0012](../adr/0012-connection-layer-and-code-mode.md) agents use the CLI, [0040](../adr/0040-work-discord-bot.md) the work Discord bot, [0043](../adr/0043-owner-dm-access.md) the owner's DM reaches every account |
| Runs at | the VPS, `atrium-discord.service`, as the user `atrium-discord`; outbound only |
| Reaches | the work account: `tasks:read:work`, `tasks:write:work`, `meetings:read:work`, `meetings:write:work`, `search` (token `discord-work`); in the owner's DM, every account (token `discord-owner`, optional) |
| Status | Live on the VPS since 2026-11-18 ([runbook](../deploy.md#discord-bot)) |

## Using it

- **In the server:** mention the bot, or reply to one of its messages, in
  any channel ("@Atrium what's due this week in Vopus?"). It answers in a
  new thread from your message, and everyone can carry on in that thread
  without mentioning it again; a message there addressed only to someone
  else (mentioning or replying to them) is left alone. Asking it inside an
  existing thread makes that thread the conversation.
- **In a DM:** the owner can always DM it. Anyone else is asked to wait,
  and the owner gets a DM with **Approve** and **Deny** buttons (sent again
  with the person's next DM if it did not get through). Approved people are
  told, and can then DM it as a conversation of their own.
- While it works it reacts 👀 and shows "typing"; ✅ or ❌ when it is done.
- Everyone has the same access as the owner, to the work account only.
  It has no Inbox: what someone asks for is done.
- **The owner's DM reaches every account**: personal and PixEngine as well
  as work, when `atrium.owner_token_env` is set
  ([ADR 0043](../adr/0043-owner-dm-access.md)). Only the owner writes
  there. In the server the owner is work-only like everyone else, because
  teammates share those conversations.
- **Deletes wait for a button.** When the agent wants to delete a task or a
  calendar entry, the bot posts the command with **Delete** and **Cancel**;
  only the person who asked (or the owner) can click them, once.
- `discord.people` in the config maps Discord users to Atrium people, so
  "my tasks" and "assign it to me" mean the person asking. Without an
  entry, the agent looks the person up by name in `atrium people`, and
  asks when it is not sure.

## How an answer works

```mermaid
sequenceDiagram
  participant U as Teammate
  participant B as atrium-discord
  participant C as codex app-server
  participant H as Hub
  U->>B: @Atrium what's due this week?
  B->>B: thread, admit (hourly limit), conversation lock
  B->>C: turn/start "[From Ivan ...] ..." (the thread's Codex thread)
  C->>B: item/tool/call atrium ["tasks","list","--project","vopus","--format","table"]
  B->>B: check the call
  B->>H: atrium CLI, token discord-work
  H-->>B: tasks
  B-->>C: the CLI's output
  C-->>B: agentMessage (final_answer), turn/completed
  B->>B: log the run and its calls
  B-->>U: reply in the thread
```

1. The bot decides whether to answer ([`bot.rs`](../../apps/discord/src/bot.rs)):
   a configured server and a message addressed to it or in a followed
   thread, or a DM from the owner or an approved person. Bots and webhooks
   are ignored. The message is admitted (and counted towards the hourly
   limit) before it waits for its conversation's turn.
2. One `codex app-server` serves every conversation
   ([`codex.rs`](../../apps/discord/src/codex.rs)), started on the first
   message and again if it stops. It runs with a cleared environment
   (Codex's login only: no Discord or hub token), every Codex tool feature
   off (`code_mode_host` included), web search, skills and notifications
   off, `--strict-config`, read-only in an empty folder, and a permission
   profile that lets Codex's tools read only system files and that folder.
   Before starting it, the bot reads `codex debug models` and writes the
   configured model's entry, patched out of code mode and without
   `apply_patch`, sub-agents or experimental tools, to
   `model-catalog.json` (`model_catalog_json`).
3. Each Discord thread or DM is a Codex thread with one dynamic tool,
   `atrium`, and the developer instructions: the bot's rules, then the
   agents' skill ([`prompt.rs`](../../apps/discord/src/prompt.rs)). Each
   message is a turn and starts with a line naming the person and, when
   configured, their Atrium person id. After a restart the thread is
   resumed from disk.
4. When the model calls `atrium`, Codex asks the bot (`item/tool/call`).
   The bot checks the call ([`tool.rs`](../../apps/discord/src/tool.rs))
   and runs the CLI with the arguments as given, no shell, and one hub
   token: `discord-owner` for a turn of the owner's in their DM (when
   configured), `discord-work` for every other. It refuses
   `inbox`, `handoff`, `events`, `suggest`, `projects archive|restore|repo`,
   `call` of any operation outside its list (`projects.update` among them),
   and any option that picks another hub or token or reads a file (`--url`,
   `--token-*`, `--keychain-*`, `--*-file`). Deletes are held for a button
   ([`agent.rs`](../../apps/discord/src/agent.rs)). Output is read up to
   60,000 characters; each call may take 90 s, and an answer 24 calls.
   Asked to add something to a meeting, the agent finds the next one and
   adds a short point under its Agenda heading with who raised it
   (`meetings update <ref> --append "- ..." --under Agenda`,
   [ADR 0041](../adr/0041-meeting-bodies.md)).
5. The bot checks every event of the turn as it comes. A message,
   reasoning, a compaction or a call of `atrium` is fine; any other item
   means a tool ran, so the turn is interrupted and the conversation starts
   a new Codex thread next time. Any other request from Codex (approvals,
   `request_user_input`) is refused. Only the final answer of a completed
   turn is posted, split at 2,000 characters, with mentions switched off.
   A failure posts a short message (usage limit, sign-in expired, too
   long), never Codex's diagnostics.

## Limits

| | |
|---|---|
| Per person | 30 messages an hour (`agent.runs_per_user_per_hour`); the owner is exempt |
| At a time | 2 answers (`agent.max_concurrent`); one at a time per conversation, in order |
| Per answer | 5 minutes (`agent.timeout_secs`), 24 tool calls, 90 s per CLI call |
| Memory | `MemoryMax=512M` for the bot and the app-server (about 100 MB idle) |

## Records

`/var/lib/atrium-discord/discord.sqlite` keeps:

- `dm_access`: who asked to DM the bot, and the owner's decision.
- `conversations`: the threads and DMs the bot follows, with their Codex
  thread (kept under `~/.codex/sessions`).
- `runs` and `tool_calls`: every answer, who asked, how it ended, tokens
  used, and every CLI call with its arguments and outcome (ran, failed,
  refused, confirm), also for answers that failed.
- `deletes`: each delete the agent asked for, who confirmed or cancelled
  it, and the result.

The hub's audit log records each write with the principal `discord-work`,
or `discord-owner` for writes from the owner's DM.

## Commands

```sh
atrium-discord run                         # the service
atrium-discord check                       # config, secrets, Codex login, the model's tools
atrium-discord ask "what's due this week?" # one turn as the owner in a DM, without Discord
atrium-discord ask --server "..."          # the same as the owner in the server (work token)
atrium-discord dm list                     # who may DM it
atrium-discord dm approve <user id>        # or deny
```

`--config` (or `ATRIUM_DISCORD_CONFIG`) defaults to
`/etc/atrium-discord/discord.yaml`; the example is
[`deploy/discord.example.yaml`](../../deploy/discord.example.yaml).

## Next

- "Add to meeting": a message command that adds a message to an upcoming
  meeting's agenda, picked from a menu. The hub has what it needs
  (`append_under`); today the same works by asking the bot.
- Slash commands, and task cards with Done, Assign to me and Due buttons.
- The person who asked in the hub's audit log, and Discord users matched to
  Notion people without config.

## Related

- [Connecting clients](../clients.md): the other agents and their tokens
- [Client and CLI](cli.md): the `atrium` command the agent runs
- [Deploy runbook](../deploy.md#discord-bot): setting it up on the VPS
