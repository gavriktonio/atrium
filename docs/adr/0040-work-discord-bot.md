# 0040: The work Discord bot

Status: Accepted (2026-11-18), amended by [0043](0043-owner-dm-access.md). Builds on [0004](0004-hermes-and-external-surfaces.md),
[0008](0008-subscription-fallback-and-portable-embeddings.md),
[0010](0010-api-access-and-mcp.md) and [0012](0012-connection-layer-and-code-mode.md).

## Context
The team wants Atrium in the work Discord server: anyone there should be
able to ask about and change the work tasks and meetings, the way the
owner's agents do with the `atrium` CLI on any machine. ADR 0004 left
outside-facing surfaces for their own ADR, with their own scoped tokens.

The research behind this choice (2026-11-18):
- The owner's Hermes (`second-brain`) has the owner's personal scopes,
  Google tools, memory and a terminal. Hermes admits people by user, role or
  channel, but every admitted person gets the same tools; per-user
  permission tiers are an open proposal (hermes-agent issue #527). Anyone in
  a shared channel could steer it towards personal data. It stays out of
  the work server.
- A second, separate Hermes for work would be quick, but costs about
  350 MB on a VPS with about 1.4 GB free, lives in Hermes's files, does not
  tell its tools who is asking, and offers only Hermes's own Discord UI.
- A small bot of Atrium's own costs about 30 MB plus a Codex process per
  answer, is tested in this repository, knows who asks, and can grow
  commands, buttons and menus later.

## Decision

### Atrium's own bot, with Codex as its agent
- `apps/discord` (`atrium-discord`, Rust, serenity) runs on the VPS as
  `atrium-discord.service`, as its own system user `atrium-discord`. It
  only connects out (the Discord gateway, OpenAI), so there is no new
  public port.
- The agent is a long-running `codex app-server` (JSON-RPC over stdio) on
  the owner's **ChatGPT subscription**, like the hub's cloud fallback (ADR
  0008), shared by every conversation. Serving other people from one
  person's plan is against OpenAI's terms; the owner accepts the risk that
  the account is limited or banned. Switching to an API key is a different
  `codex login`, not a code change.
- **The model has one tool, the bot's.** The bot registers `atrium` as a
  dynamic tool on each Codex thread: the model calls it, Codex passes the
  call to the bot (`item/tool/call`), and the bot checks and runs it. None
  of Codex's own tools are offered:
  - every tool feature is switched off, `code_mode_host` included;
  - the model's catalog entry is patched (`model_catalog_json`) out of
    code mode (`tool_mode: direct`), without `apply_patch`, sub-agents and
    experimental tools. The models ship as `code_mode_only` with those
    built in, and the feature flags do not reach them; the bot builds the
    patched entry from `codex debug models` each time it starts Codex;
  - a Codex permission profile lets Codex's tools read only system files
    and the empty working folder, in case a file tool comes back.
  The model then reports only `atrium` and `request_user_input`, which the
  bot refuses (`atrium-discord check` asks it, after every Codex update).
- **How it got here.** A first design gave Codex an MCP tool that ran the
  CLI. MCP calls need Codex's code mode, which also offered `exec`,
  `apply_patch` (it reads files, even under `-s read-only`) and
  sub-agents. A second design gave Codex no tools at all and ran each step
  as its own `codex exec`, answering in JSON; that was safe but slow (a
  process and a cold prompt cache per step). The app-server keeps one
  process and the cache, about 2 s per model request.
- The bot runs the CLI with no shell, a cleared environment holding only
  the hub URL and the bot's token, and an allow-list: the commands and
  operations the bot serves, no options that pick another hub or token or
  read a local file (`--url`, `--token-*`, `--keychain-*`, `--*-file`), and
  no `projects archive|restore|repo` or `call projects.update` (hub
  settings that hand-offs use). Codex never sees a token. Every event is
  checked: an item other than a message, reasoning, a compaction or a call
  of `atrium` interrupts the turn and drops the thread, and Codex's other
  requests to the bot (approvals, user input) are refused.
- The agent reads the same skill as every other agent
  (`integrations/skills/atrium/SKILL.md`), after the bot's own rules: no
  Inbox, the person asking is not always the owner, short Discord replies.

### Who may use it, and what it reaches
- **The work account only**, through the hub token `discord-work`:
  `tasks:read:work`, `tasks:write:work`, `meetings:read:work`,
  `meetings:write:work` and `search` (which is filtered by account). No
  inbox, email, hand-off, capture or personal scopes.
- **Everyone has the same access.** Anyone in a configured server can use
  it in any channel, with the owner's access to the work account. There
  are no permission levels. The token is the boundary: a talked-into agent
  can do no more than any teammate could ask for.
- It answers an @mention in a new thread from that message (or in the
  thread it was asked in), then every message in that thread that does not
  mention only someone else. It leaves
  any server not in `discord.guilds`.
- **DMs need the owner's approval, per person.** A new person is asked to
  wait and the owner gets a DM with Approve and Deny buttons; the decision
  is kept (`atrium-discord dm list|approve|deny` too).
- **Deletes wait for a button.** The bot never runs a delete the agent
  asks for (`tasks delete`, `meetings delete` or their `call`): it posts
  the command with Delete and Cancel buttons that only the person who asked
  (or the owner) can click. Deleted tasks go to Notion's trash.

### Conversations, limits and records
- Each Discord thread or DM is a Codex thread, kept on disk and resumed
  after a restart (`thread/resume`).
- At most 30 messages per person per hour (the owner is exempt), counted
  when a message is admitted so a burst cannot pass it; two answers at a
  time; five minutes and 24 tool calls per answer. A failed or unfinished
  turn posts a short message, never the agent's partial text or Codex's
  diagnostics; only the final answer of a completed turn is posted.
- The bot records every run and tool call with the Discord user who asked
  (`/var/lib/atrium-discord/discord.sqlite`). The hub's audit log records
  the writes as `discord-work`; Notion shows the Atrium integration as the
  editor.

### Later
- An "Add to meeting" message command: pick an upcoming meeting from a
  menu and the message is added to its agenda (TAS-364). Needs meeting
  bodies on the hub (`meetings.body`, append), which do not exist yet.
- Slash commands and task cards with buttons (Done, Assign to me, Due).
- Discord users matched to Notion people from a people directory; for now
  `discord.people` in the config.
- The person who asked in the hub's audit log, not only the bot's.

## Consequences
- Messages, task and meeting content the agent reads go to OpenAI.
- Every answer starts a Codex process and counts against the owner's plan
  limits; a busy channel can use them up.
- New Codex versions can add tools or rename flags. Pin the version on the
  VPS, check `codex features list` before updating, and keep the stream
  check.
- The app-server, its patched catalog and dynamic tools are experimental
  parts of Codex and may change between versions: pin the version and run
  `atrium-discord check` after each update. If the catalog patch stopped
  applying, the model would fall back to code mode with its host off, and
  tool calls would fail rather than reach files.
- The app-server uses about 100 MB while it runs.
- Teammates can change work tasks and meetings through the bot as the
  owner could, and delete them with a click. The bot's log says who asked
  and who confirmed.
- The bot is a second service to deploy; its runbook is in
  [deploy.md](../deploy.md#discord-bot).
