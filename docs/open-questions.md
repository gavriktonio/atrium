# Open questions

Answered questions became the ADRs in [adr/](adr/). Still open:

1. ~~Stack~~: Rust, confirmed (ADR 0006).
2. **Notion details**: how consistent are the task/calendar child databases
   across project pages, and where do work meetings without a project go?
   Personal workspace answered in [notion-structure.md](notion-structure.md):
   two layouts (project pages with their own task database, and a central
   task database related to a projects database), consistent within a
   template. Work meetings are still open until the work workspace is
   introspected.
3. **Work Notion meetings DB**: a direct target for OpenWhispr pushes, or
   per-project calendar databases only?
4. **VPS cleanup**: what can be removed to free RAM and disk (e.g. the
   three dashboards)?
5. **Notion relay migration**: its webhook needs public ingress. Keep
   Hermes's existing Caddy route, or give lifehub its own path?
