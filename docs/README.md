# Atrium wiki

Atrium is a personal life-management hub. It brings tasks, meetings, notes,
email and project context from many systems into one place, with local AI
helping out and several control surfaces: a menu bar capture app, MCP for
agents, a REST API and the Atrium app (dashboard) on the desktop and Android. The hub runs on the VPS
`hermes-live` and is written in Rust ([ADR 0006](adr/0006-language-and-stack.md)).

There is also a one-page [plan overview](plan.html) for a quick visual tour.

## Principles

1. **Systems of record stay where they are.** Tasks live in Notion and
   meetings in Notion / Google Calendar. Atrium syncs, indexes and acts on
   them; it does not replace them ([ADR 0001](adr/0001-systems-of-record.md)).
2. **Everything is a plugin.** Every external system is a connector that
   implements typed capabilities. Every UI and agent is a client of one
   API: the core is a connection layer, and its operation catalog is the
   contract ([ADR 0012](adr/0012-connection-layer-and-code-mode.md)).
3. **AI proposes, the human confirms.** Background AI output becomes a
   *suggestion* with visible guesses you can edit. It is written to the
   systems of record only after you confirm. An agent you ask directly may
   write ([ADR 0010](adr/0010-api-access-and-mcp.md)).
4. **Local first for AI.** The local Qwen model on the Mac is the default.
   Cloud models are a fallback ([ADR 0003](adr/0003-ai-policy.md),
   [ADR 0008](adr/0008-subscription-fallback-and-portable-embeddings.md)).
5. **Always on.** The hub runs on the VPS, so it keeps working when the
   personal machines are offline ([ADR 0002](adr/0002-hosting-and-isolation.md)).

## Map

```mermaid
flowchart LR
  subgraph mac["Mac / PC"]
    edge["Atrium app<br/>dashboard, capture"]
    agents["Claude Code, Codex, T3<br/>atrium CLI"]
    ollama["Ollama<br/>Qwen + embeddings"]
  end
  subgraph vps["VPS hermes-live (tailnet only)"]
    hermes["Hermes"]
    discord["Discord bot<br/>Codex + atrium CLI"]
    hub["Hub<br/>sync, store, API, MCP"]
  end
  subgraph sor["Systems of record"]
    notion["Notion<br/>personal + work"]
    google["Google Calendar, Gmail"]
  end
  edge -- "/v1" --> hub
  agents -- "/v1 (CLI), /mcp" --> hub
  hermes -- "/mcp" --> hub
  discord -- "/v1 (CLI), work only" --> hub
  ollama -- "AI jobs, embeddings" --> hub
  hub <--> notion
  hub <--> google
```

| Area | Page | Code | Track |
|---|---|---|---|
| The whole system | [Architecture](architecture.md) | | |
| Hub service, store, API, MCP | [Hub](components/hub.md) | `apps/hub`, `crates/store` | M0, M4 |
| Notion | [Notion connector](components/notion.md) | `connectors/notion` | M1 |
| AI router, knowledge base | [AI and knowledge base](components/ai-kb.md) | `crates/ai`, `crates/kb` | M2 |
| Dashboard, capture | [Atrium app](components/edge.md) | `apps/edge` | M3, M6 |
| API client, `atrium` CLI | [Client and CLI](components/cli.md) | `crates/client`, `apps/cli` | M4 |
| Calendars, the Google projection | [Calendars and meetings](components/calendar.md) | `connectors/google`, `apps/hub/src/calendar.rs` | M5 |
| Toggl → Notion time tracking | [Time tracking](components/time-tracking.md) | `connectors/toggl`, `apps/hub/src/time_tracking.rs` | M7 |
| Gmail and work mail into the Inbox | [Email](components/email.md) | `connectors/google`, `apps/hub/src/gmail.rs` | M8 |
| The team's Discord bot | [Discord bot](components/discord.md) | `apps/discord` | surfaces |
| Shared contracts | [Glossary](glossary.md), [Architecture](architecture.md#core-concepts) | `crates/core` | all |
| Running it | [Deploy runbook](deploy.md), [Connecting clients](clients.md) | `deploy/`, `integrations/` | M0, M4 |
| Why it is this way | [Decision records](adr/README.md) | | |
| What's next | [Roadmap](roadmap.md), [Open questions](open-questions.md) | | |

## Where to start

- **New to Atrium:** [Architecture](architecture.md), then the
  [Roadmap](roadmap.md) for where things stand.
- **An agent about to change code:** [AGENTS.md](../AGENTS.md) for the
  rules, then the component page of your track and the ADRs it links.
- **Operating the VPS:** [Deploy runbook](deploy.md).
- **Connecting an agent or app:** [Connecting clients](clients.md), then
  [Client and CLI](components/cli.md) for the `atrium` command.
- **Looking up a term** (`ref`, scope, outbox, embedding space):
  [Glossary](glossary.md).

## About this wiki

The wiki is the Markdown in `docs/`, readable as-is on GitHub or by an
agent, and built into an HTML book with [mdBook](https://rust-lang.github.io/mdBook/):

```sh
brew install mdbook          # or: cargo install mdbook
mdbook serve docs --open     # live preview at http://localhost:3000
mdbook build docs            # -> target/book/index.html
```

Conventions for pages:

- Start with a short paragraph saying what the page covers. Component pages
  then have an "At a glance" table (code, track, decisions, status).
- Link generously: to other pages, ADRs and code. Links are relative paths
  (`../apps/edge/README.md`); in the HTML book, links that leave `docs/`
  open the file on GitHub.
- Diagrams are ` ```mermaid ` blocks. GitHub and the book both draw them,
  and an agent can read their source.
- Every page is listed in [SUMMARY.md](SUMMARY.md), which is the sidebar.
  `mdbook build` fails on a page that is listed but missing.
- Decisions go into a new ADR ([how](adr/README.md#writing-one)); pages
  describe the current state and link to the ADRs behind it.
