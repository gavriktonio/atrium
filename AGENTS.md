# Agent guide

lifehub is a personal life-management hub written in Rust (ADR 0006).
Before you change anything, read [docs/architecture.md](docs/architecture.md),
[docs/roadmap.md](docs/roadmap.md) and the ADRs in [docs/adr/](docs/adr/).

## Layout
```
crates/core        shared contracts: model, connector traits, mapping format, capture, suggestions, config
crates/store       SQLite + named migrations (each module registers its own)
crates/ai          AI router and providers (track M2)
crates/kb          knowledge base: FTS5 + sqlite-vec (track M2)
connectors/notion  Notion connector (track M1)
apps/hub           the VPS service: API, MCP, sync, deploy (track M0)
apps/edge          menu bar app (track M3, ADR 0009): capture/ (OS backends), client/, app/ (Tauri 2), ui/
apps/web           dashboard PWA, TypeScript (M6)
config/            example config and mappings; real config is git-ignored
deploy/            VPS provisioning and systemd units (track M0)
integrations/      agent skills and client snippets for the MCP server (M4)
```

## Rules
- Before you push: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` must pass. CI runs the same (Linux excludes `lifehub-edge`, which `edge.yml` builds on macOS).
- Stay in your track's directories. `crates/core` is shared: only make additive changes there, keep them small, and mention them in your PR description.
- Migrations are append-only and named `<module>/NNNN_name`.
- Never commit secrets, tokens or personal data, and never commit real Notion/email content as fixtures. Anonymise it first. Secrets come from env vars named by `*_env` config fields.
- Any write to an external system (Notion, Google, email) goes through the outbox and the audit log.
- Treat the OpenWhispr SQLite DB as read-only.
- The hub deploys to the VPS `hermes-live` (tailnet) as the dedicated `lifehub` user. Never touch Hermes's files, services or config.
- Record significant decisions as ADRs in `docs/adr/`.
