# Open questions

Answered questions became the ADRs in [adr/](adr/README.md). Still open:

1. ~~Stack~~: Rust, confirmed (ADR 0006).
2. **Notion details**: how consistent are the task/calendar child databases
   across project pages, and where do work meetings without a project go?
   Answered in [notion-structure.md](notion-structure.md): consistent within
   a template, so each database gets its own mapping. A project is the
   top-level page above its databases, or a row of a projects database
   (personal only). Work meetings go to one shared calendar, tagged by a
   `Project` multi-select.
3. **Work Notion meetings DB**: a direct target for OpenWhispr pushes, or
   per-project calendar databases only? Introspection found one shared work
   calendar tagged by project and no per-project ones
   ([notion-structure.md](notion-structure.md)), so the shared calendar
   looks like the target.
4. **VPS cleanup**: what can be removed to free RAM and disk (e.g. the
   three dashboards)?
5. ~~Notion relay migration~~: not needed. The relay only forwarded tasks
   delegated to Crisp, that property is gone, and the relay was already off.
   The hub keeps polling and has no public ingress (TAS-220).
