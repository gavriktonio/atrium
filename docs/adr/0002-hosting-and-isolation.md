# 0002: Hosting and isolation

Status: Accepted (2026-11-08). Amended by [0039](0039-shared-calendars.md): one public port, for subscribe links.

- The hub runs on the VPS (`hermes-live`) under a **dedicated `atrium` Unix
  user** with its own home, secrets and data directory. Hermes runs as
  `hermes`, so neither can read the other's tokens.
- Reachable over Tailscale only. Any public ingress (Notion webhooks)
  is added later, as a single narrow path.
- The Mac runs the edge app (capture, OpenWhispr watcher, notifications) and
  provides Qwen over the tailnet.
- The VPS is small (2 vCPU, about 3.6 GiB RAM, shared with Hermes), so the
  hub must stay light. See 0003 for keeping heavy compute off it.
