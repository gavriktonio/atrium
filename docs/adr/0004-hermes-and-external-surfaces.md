# 0004: Hermes and external surfaces

Status: Accepted (2026-11-08)

- Hermes becomes a **client of lifehub over MCP**, like any other agent. Only
  the owner can reach Hermes, so it gets a normal (not reduced) token for now.
- The existing Hermes Notion Tasks webhook relay and the Toggl → Notion
  time-tracking sync **move into lifehub** as connectors/jobs. Hermes keeps
  only what it needs as a chat agent.
- Outside-facing surfaces (the work Discord server, anything other people
  can reach) are deferred. When they come, they get their own scoped tokens
  and their own ADR.
