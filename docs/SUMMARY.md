# Summary

[Atrium wiki](README.md)

# Overview

- [Architecture](architecture.md)
- [Roadmap](roadmap.md)
- [Safe refactoring plan](refactoring.md)
- [Glossary](glossary.md)

# Components

- [Hub](components/hub.md)
- [Notion connector](components/notion.md)
  - [Notion structure](notion-structure.md)
- [AI and knowledge base](components/ai-kb.md)
- [Atrium app (edge)](components/edge.md)
  - [Capture probe](capture-probe.md)
  - [Apple Mail probe](apple-mail-probe.md)
- [Client and CLI](components/cli.md)
- [Calendars and meetings](components/calendar.md)
- [Time tracking](components/time-tracking.md)
- [Email](components/email.md)
- [Discord bot](components/discord.md)

# Guides

- [Deploy runbook](deploy.md)
- [Connecting clients](clients.md)
- [Chat from a capture](chat.md)
- [Hand off to T3](handoff.md)
- [CI and the runners](ci.md)

# Decisions

- [Decision records](adr/README.md)
  - [0001 Systems of record](adr/0001-systems-of-record.md)
  - [0002 Hosting and isolation](adr/0002-hosting-and-isolation.md)
  - [0003 AI provider policy](adr/0003-ai-policy.md)
  - [0004 Hermes and external surfaces](adr/0004-hermes-and-external-surfaces.md)
  - [0005 Capture on the Mac](adr/0005-mac-capture.md)
  - [0006 Language and stack](adr/0006-language-and-stack.md)
  - [0007 Build, deploy and the write path](adr/0007-build-and-deploy.md)
  - [0008 Subscription fallback and portable embeddings](adr/0008-subscription-fallback-and-portable-embeddings.md)
  - [0009 Cross-platform edge app](adr/0009-cross-platform-edge-app.md)
  - [0010 API access and MCP](adr/0010-api-access-and-mcp.md)
  - [0011 Rename to Atrium](adr/0011-rename-to-atrium.md)
  - [0012 Connection layer, API as the contract](adr/0012-connection-layer-and-code-mode.md)
  - [0013 The dashboard is the app](adr/0013-dashboard-in-the-app.md)
  - [0014 Start chat from a capture](adr/0014-start-chat-from-a-capture.md)
  - [0015 Task keys](adr/0015-task-keys.md)
  - [0016 Calendars and the Google projection](adr/0016-calendars-and-google-projection.md)
  - [0017 Rich tasks](adr/0017-rich-tasks.md)
  - [0018 The dashboard redesign](adr/0018-dashboard-redesign.md)
  - [0019 Delete, move and the app's settings](adr/0019-delete-move-and-app-settings.md)
  - [0020 Archived projects on the hub](adr/0020-archived-projects-on-the-hub.md)
  - [0021 Rich page bodies and a block editor](adr/0021-rich-page-bodies.md)
  - [0022 Task sizes and subtasks](adr/0022-task-sizes-and-subtasks.md)
  - [0023 Hand off tasks to T3](adr/0023-hand-off-to-t3.md)
  - [0024 Hand-off amendments](adr/0024-hand-off-amendments.md)
  - [0025 Hand off to another machine](adr/0025-hand-off-to-other-machines.md)
  - [0026 Time tracking from Toggl](adr/0026-time-tracking-from-toggl.md)
  - [0027 The Today widget](adr/0027-today-widget.md)
  - [0028 Task dependencies](adr/0028-task-dependencies.md)
  - [0029 Task order and finished tasks](adr/0029-task-order-and-finished-tasks.md)
  - [0030 Inbox items](adr/0030-inbox-items.md)
  - [0031 Meeting notes](adr/0031-meeting-notes.md)
  - [0032 Blocked tasks in the app](adr/0032-blocked-tasks-in-the-app.md)
  - [0033 Email classification](adr/0033-email-classification.md)
  - [0034 Learning from dismissals](adr/0034-learning-from-dismissals.md)
  - [0035 CI on runners on the Mac](adr/0035-self-hosted-runners.md)
  - [0036 Processing a meeting note again](adr/0036-process-a-note-again.md)
  - [0037 Every task has a status](adr/0037-every-task-has-a-status.md)
  - [0038 The Android widget's background refresh](adr/0038-android-widget-background-refresh.md)
  - [0039 Shared calendars: series and connections](adr/0039-shared-calendars.md)
  - [0040 The work Discord bot](adr/0040-work-discord-bot.md)
  - [0041 Meeting page bodies](adr/0041-meeting-bodies.md)
  - [0042 Meeting attendees in OpenWhispr](adr/0042-meeting-attendees-in-openwhispr.md)
  - [0043 The owner's DM with the Discord bot](adr/0043-owner-dm-access.md)
- [Open questions](open-questions.md)

# Background

- [Prior art and research](research.md)
