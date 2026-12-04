# 0043: The owner's DM with the Discord bot reaches every account

Status: Accepted (2026-12-04). Amends [0040](0040-work-discord-bot.md).

## Context
ADR 0040 gave the work Discord bot one hub token, `discord-work`, that
reaches only the work account, so the team's projects (XRIT, Vopus), and
everyone has the same access. The owner also wants to ask the bot about
their other projects (personal, PixEngine) from Discord. Nobody else should
get that access.

A turn's access cannot simply follow the person asking. In a server thread
everyone shares one Codex conversation: what the owner's turn read, posted
or not, stays in the context for a teammate's next turn, and a teammate's
message could steer the agent on the owner's next turn, when it holds the
wider token.

## Decision
- An optional second hub token, `atrium.owner_token_env` in the bot's
  config (`discord-owner` on the hub), with the owner's agents' scopes:
  `tasks:read`, `meetings:read`, `search`, and `tasks:write` and
  `meetings:write` for `personal`, `work` and `pixengine`. No inbox or
  hand-off scopes. The bot's command allow-list does not change.
- The bot uses it **only in the owner's own DM with the bot**: a turn
  whose author is `discord.owner`, in a DM. Nobody else can write in that
  conversation. A delete asked for there and confirmed there runs with the
  same token.
- Everywhere else, the owner's turns in the server included, the bot uses
  `discord-work` as before. Without `owner_token_env`, the owner's DM is
  work-only too.
- The owner's DM gets its own opening for the agent's instructions (every
  account, only the owner writes here); the rest of the rules are the same.
- `atrium-discord ask` runs as the owner in a DM, so it checks the owner's
  token; `ask --server` checks the work token.

## Consequences
- Personal and PixEngine tasks, meetings and calendars the owner asks
  about in the DM go to OpenAI, as the work ones already do.
- The owner's Discord account becomes a way into every account: whoever
  controls it can read and change them through the bot. Revoke
  `discord-owner` on the hub to cut that off without stopping the bot.
- The hub's audit log records writes from the DM as `discord-owner`, so
  they are told apart from the team's (`discord-work`).
