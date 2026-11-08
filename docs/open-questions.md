# Open questions

Answered questions became the ADRs in [adr/](adr/). Still open:

1. **Stack**: confirm Rust for the hub + edge app, with a TS web UI (ADR 0006).
2. **Notion details** (to be verified by introspection in M1): how
   consistent are the task/calendar child databases across project pages,
   and where do work meetings without a project go?
3. **Work Notion meetings DB**: a direct target for OpenWhispr pushes, or
   per-project calendar databases only?
4. **VPS cleanup**: what can be removed to free RAM and disk (e.g. the
   three dashboards)?
5. **Notion relay migration**: its webhook needs public ingress. Keep
   Hermes's existing Caddy route, or give lifehub its own path?
