# lifehub

A personal life-management hub. It brings tasks, meetings, notes, email and
project context from many systems into one place, with local AI helping out
and several control surfaces (dashboard, hotkeys, MCP for agents, chat).

> Working name. Rename freely.

## Principles

1. **Systems of record stay where they are.** Tasks live in Notion and
   meetings in Google Calendar / Notion. lifehub syncs, indexes and acts on
   them; it does not replace them.
2. **Everything is a plugin.** Every external system is a connector that
   implements typed capabilities. Every UI is a client of one API.
3. **AI proposes, the human confirms.** AI output becomes a *suggestion* with
   visible guesses you can edit. It is written to the systems of record only
   after you confirm, unless an explicit rule says otherwise.
4. **Local first for AI.** The local Qwen model on the Mac is the default.
   Cloud models are a per-job fallback, governed by a privacy policy.
5. **Always on.** The hub runs on the VPS (`hermes-live` on the tailnet), so
   it keeps working when the personal machines are offline.

## Docs

- [Plan overview (web page)](https://claude.ai/artifact/9KW3iJJYVVejgHBV9Pe4L2), source in `docs/plan.html`
- [Architecture](docs/architecture.md)
- [Roadmap and work breakdown](docs/roadmap.md)
- [Open questions](docs/open-questions.md)
- [Prior art and research](docs/research.md)
- [Architecture decision records](docs/adr/)
