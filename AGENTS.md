# Agent guide

Atrium is a personal life-management hub written in Rust (ADR 0006).
Before you change anything, read [docs/architecture.md](docs/architecture.md),
[docs/roadmap.md](docs/roadmap.md), the component page for your track in
[docs/components/](docs/README.md#map) and the ADRs it links
([index](docs/adr/README.md)). [docs/README.md](docs/README.md) is the wiki's
home page and [docs/glossary.md](docs/glossary.md) defines the shared terms.

## Layout
```
crates/core        shared contracts: model, connector traits, mapping format, capture, suggestions, config
crates/store       SQLite + named migrations (each module registers its own)
crates/ai          AI router and providers (track M2); email/ classifies email (M8, ADR 0033)
crates/kb          knowledge base: FTS5 + sqlite-vec (track M2)
crates/client      typed client for the hub's /v1 API (edge app, CLI)
connectors/notion  Notion connector (track M1)
connectors/google  Google Calendar (service account, Calendar v3, projection bodies; M5, ADR 0016) and
                   Gmail (OAuth as the user, read-only, Pub/Sub pull; M8)
connectors/toggl   Toggl Track connector, read-only, for time tracking (M7, ADR 0026)
apps/hub           the VPS service: API, MCP, sync, deploy (track M0); ops.rs is the API contract (ADR 0012)
apps/cli           the `atrium` CLI: the API from a shell, for agents and scripts
apps/discord       the work Discord bot (ADR 0040): a Codex app-server whose one tool, atrium, the bot runs; on the VPS
apps/edge          the Atrium app (M3, M6; ADR 0009, 0013): dashboard on desktop and Android, menu bar capture;
                   capture/ (OS backends), client/ (store, queues, sync), app/ (Tauri 2), ui/, dev/fake_hub.py,
                   widget/macos (the Today widget, WidgetKit; ADR 0027; on Android it is in
                   app/gen/android/…/widget/)
config/            example config and mappings; real config is git-ignored
deploy/            VPS provisioning and systemd units (track M0)
.github/           workflows, and runners/: the self-hosted CI runners on the Mac (ADR 0035)
.githooks/         pre-push: CI's checks before a push (git config core.hooksPath .githooks)
integrations/      agent skills, client snippets for the MCP server (M4), the Pi extension for chats
docs/              the wiki (mdBook): architecture, components, guides, ADRs
```

## Rules
- Before you push: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` must pass. CI runs the same (Linux excludes `atrium-edge`, which `edge.yml` builds on macOS), on runners on the Mac ([docs/ci.md](docs/ci.md)); the pre-push hook in `.githooks/` runs them for you.
- Stay in your track's directories. `crates/core` is shared: only make additive changes there, keep them small, and mention them in your PR description.
- Migrations are append-only and named `<module>/NNNN_name`.
- Never commit secrets, tokens or personal data, and never commit real Notion/email content as fixtures. Anonymise it first. Secrets come from env vars named by `*_env` config fields.
- Any write to an external system (Notion, Google, email) goes through the outbox and the audit log.
- New API operations start in the hub's operation catalog (`apps/hub/src/ops.rs`); regenerate `docs/api/openapi.json` with `ATRIUM_UPDATE_OPENAPI=1 cargo test -p atrium-hub openapi` (ADR 0012).
- Treat the OpenWhispr SQLite DB and Apple Mail's store as read-only.
- The hub deploys to the VPS `hermes-live` (tailnet) as the dedicated `atrium` user. Never touch Hermes's files, services or config.
- Record significant decisions as ADRs in `docs/adr/` ([how](docs/adr/README.md#writing-one)).

## Docs
- `docs/` is a wiki: plain Markdown, also built as an HTML book with mdBook
  (`docs/book.toml`). Follow the page conventions in
  [docs/README.md](docs/README.md#about-this-wiki).
- When a change alters behaviour, a flow or an operating step, update the
  page that describes it in the same PR. New pages go into
  `docs/SUMMARY.md` (the sidebar).
- Links are relative paths; diagrams are ` ```mermaid ` blocks.
- Check before you push: `mdbook build docs` and
  `lychee --offline --include-fragments --no-progress docs README.md AGENTS.md`.
  CI runs the same (`docs.yml`).
