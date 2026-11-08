# Agent guide

lifehub is a personal life-management hub. Before you change anything, read
[docs/architecture.md](docs/architecture.md) and [docs/roadmap.md](docs/roadmap.md).

- Development happens on the Mac. The hub deploys to the VPS `hermes-live`
  (tailnet) and runs there as the dedicated `lifehub` user. The edge app runs on the Mac.
- Never commit secrets, tokens or personal data, and never commit real
  Notion/email content as fixtures. Anonymise it first.
- Connectors must not be imported by `packages/core`. Add capabilities
  through the connector SDK.
- Any write to an external system (Notion, Google, email) goes through the
  outbox and the audit log.
- Treat the OpenWhispr SQLite DB as read-only.
- Record significant decisions as ADRs in `docs/adr/`.
