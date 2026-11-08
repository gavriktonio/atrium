# Connecting clients

How Claude Code, Codex, T3 agents and Hermes connect to the hub's MCP
server, and how the REST API is reached. The decisions behind it are in
[ADR 0010](adr/0010-api-access-and-mcp.md).

| | |
|---|---|
| MCP endpoint | `http://hermes-live:7410/mcp` (Streamable HTTP) |
| REST base | `http://hermes-live:7410/v1` |
| Auth | `Authorization: Bearer <token>`, one token per client |
| Reachable from | the tailnet only |

## 1. Allow port 7410 on the tailnet (once)
Other machines time out on 7410 until the Tailscale access policy allows
it. See [deploy.md](deploy.md#tailnet-access). Check from the Mac:

```sh
curl -fsS http://hermes-live:7410/health
```

## 2. Create a token per client
On the VPS, as the `lifehub` user (see [deploy.md](deploy.md#running-hub-commands-on-the-vps)
for the full `runuser` incantation):

```sh
lifehub-hub token create claude-mac \
  --scope tasks:read --scope tasks:write:personal \
  --scope suggestions:write --scope search
```

It prints the token once. Store it in the client machine's keychain or a
git-ignored env file, never in a repo.

Suggested tokens:

| Client | Name | Scopes |
|---|---|---|
| Claude Code / T3 on the Mac | `claude-mac` | `tasks:read tasks:write:personal suggestions:write search` |
| Codex on the Mac | `codex-mac` | same |
| Claude Code / Codex on the PC | `agents-pc` | same |
| Hermes | `hermes` | same (ADR 0004: Hermes is owner-only, so a normal token) |
| Edge app | (the `hub.api_token_env` token) | `*` |
| Background jobs that should only propose | e.g. `rules` | `tasks:read suggestions:write` |

Agents never get `suggestions:review`: accepting a suggestion is for you,
in the edge app or the dashboard.

```sh
lifehub-hub token list
lifehub-hub token revoke codex-mac
```

## 3. Register the MCP server

### Claude Code (and T3 threads running Claude)
```sh
export LIFEHUB_TOKEN=...   # e.g. from the keychain in ~/.zshrc:
# export LIFEHUB_TOKEN="$(security find-generic-password -s lifehub-mcp -w)"
claude mcp add --scope user --transport http lifehub http://hermes-live:7410/mcp \
  --header 'Authorization: Bearer ${LIFEHUB_TOKEN}'
claude mcp list
```

The single quotes keep `${LIFEHUB_TOKEN}` literal, so Claude Code expands
it at start-up and the token is not written into `~/.claude.json`.

### Codex (and T3 threads running Codex)
In `~/.codex/config.toml`:

```toml
[mcp_servers.lifehub]
url = "http://hermes-live:7410/mcp"
bearer_token_env_var = "LIFEHUB_TOKEN"
```

### The PC
Same as above with the PC's own token. On Windows, set `LIFEHUB_TOKEN` as
a user environment variable.

### Hermes
lifehub never edits Hermes's files (AGENTS.md), so add this yourself. Hermes
runs on the same VPS, so it reaches the hub on the tailnet address. In
Hermes's config, under `mcp_servers`:

```yaml
mcp_servers:
  lifehub:
    url: "http://100.67.16.14:7410/mcp"
    headers:
      Authorization: "Bearer ${LIFEHUB_TOKEN}"
```

Put the `hermes` token in Hermes's own secrets as `LIFEHUB_TOKEN`, then
restart Hermes. Check the exact keys against the Hermes version you run:
some versions want the header value written out rather than taken from an
env var.

## 4. Install the T3 skill
The skill tells agents when to reach for lifehub (a task, a deadline, "what's
on today", project context). Link it into each agent's skills folder:

```sh
ln -s "$PWD/integrations/skills/lifehub" ~/.claude/skills/lifehub
ln -s "$PWD/integrations/skills/lifehub" ~/.codex/skills/lifehub
```

## MCP tools

| Tool | Scope | What it does |
|---|---|---|
| `today` | `tasks:read` | Your open tasks due today or overdue, across every account |
| `list_tasks` | `tasks:read` | Tasks filtered by account, project, assignee, due date, status, text |
| `list_projects` | `tasks:read` | Projects with their task databases and assignable people, to pick a target |
| `create_task` | `tasks:write:<account>` | Creates a task through the outbox; returns its Notion link, or "queued" |
| `update_task` | `tasks:write:<account>` | Changes title, status, priority or due date of a task |
| `create_suggestion` | `suggestions:write` | Proposes a task for you to accept later, instead of writing it |
| `search_context` | `search` | Searches the knowledge base (Notion project pages for now) |

Results only include accounts the token may read. Writes to read-only
accounts (the work Notion) are refused whatever the token says.

## REST
The same operations are under `/v1` for the edge app and the dashboard. The
request and response types live in `crates/core/src/api.rs`, which lists
every route. `GET /v1/events` is a Server-Sent Events stream (`events`
scope).
