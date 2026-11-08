# Open questions

Answers go inline. Decisions that come out of them become ADRs.

## Privacy and scope
1. **Work data policy.** Is it OK, both for you and for your employer, to keep
   work Notion/Calendar/email tokens and cached data on the personal VPS? May
   work content ever go to a cloud LLM, or is it local-Qwen-only?
2. **Cloud fallback.** Which jobs may fall back to ChatGPT/OpenAI when the
   Mac is offline: everything, personal data only, or nothing (queue until
   the Mac is back)?

## Notion
3. How many task databases are there per workspace, and does each one have a
   Projects database with relations? Or is "project" a select/text field?
4. Is the work Notion meetings database the place where meeting notes should
   end up for *all* meetings, or only work meetings? Where do personal
   meeting notes go?
5. Are assignees Notion people properties (which need workspace members), or
   free text/relations to a People database?

## Calendar and email
6. Which Google accounts are there (personal, work Workspace)? Is the work
   calendar Google or Microsoft?
7. Source of truth for work meetings: the Notion meetings DB → Google, Google
   → Notion, or truly two-way?
8. Should tasks become calendar blocks (time-blocking), or only appear as
   deadlines in the dashboard?
9. Which mailboxes should be monitored, and what makes an email "important"
   to you (senders, projects, keywords, waiting-on-me)?

## Surfaces
10. Hermes: confirm it should be a *client* of lifehub over MCP with a narrow
    token, rather than the brain that holds the data.
11. Discord: who else is in the servers the bot can see? Should lifehub
    answer only in DMs from your user id?
12. Mac capture: is a Raycast extension acceptable (it is not installed now),
    or do you prefer a native menubar app or Hammerspoon?
13. Do you need phone access beyond the PWA over Tailscale (e.g. Android
    share-sheet → "add as task")?

10a. Hermes already runs a Notion Tasks webhook relay and a Toggl → Notion
     sync. Should lifehub take these over, or leave them in Hermes and
     consume their output?
10b. Hermes sends everything to OpenAI (`redact_pii: false`). If Hermes
     gets lifehub's MCP, everything it reads goes to the cloud. Should
     Hermes's token exclude work data?
10c. The VPS has 2 vCPU and 3.6 GiB RAM, shared with Hermes. Are you OK
     upgrading it if the hub and the knowledge index need more?

## Project
14. First vertical slice: meetings → Notion + tasks, the Today dashboard, or
    capture anywhere?
15. Stack: are you OK with TypeScript end to end?
16. Name, plus a private GitHub repo `gavriktonio/<name>`?
17. Existing knowledge: an Obsidian vault, Notion wiki pages, repo READMEs?
    What should the knowledge base index first?
