# Atrium

A personal life-management hub. It brings tasks, meetings, notes, email and
project context from many systems into one place, with local AI helping out
and several control surfaces (dashboard, hotkeys, a CLI and MCP for agents,
chat). Its core is a connection layer: everything goes through one API,
described by `GET /v1/openapi.json` ([ADR 0012](docs/adr/0012-connection-layer-and-code-mode.md)).

> Working name. Rename freely.

## Docs

The docs are a wiki in [`docs/`](docs/README.md): plain Markdown you can read
here on GitHub, also built as an HTML book with mdBook
(`mdbook serve docs --open`).

- [Wiki home](docs/README.md): principles, a map of the system, where to start
- [Architecture](docs/architecture.md) and the component pages
  ([hub](docs/components/hub.md), [Notion](docs/components/notion.md),
  [AI and knowledge base](docs/components/ai-kb.md), [Atrium app](docs/components/edge.md),
  [client and CLI](docs/components/cli.md), [calendars](docs/components/calendar.md))
- [Roadmap](docs/roadmap.md) and the [plan overview page](https://claude.ai/artifact/9KW3iJJYVVejgHBV9Pe4L2) (source `docs/plan.html`)
- [Deploy runbook](docs/deploy.md), [connecting clients](docs/clients.md)
- [Decision records](docs/adr/README.md)
