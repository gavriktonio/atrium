# Atrium app

The Atrium app is the dashboard and the capture tool in one Tauri 2 app.
On the Mac (and later Windows) it lives in the menu bar: press the hotkey
on selected text anywhere and a pre-filled "new task" form opens, with the
hub's guesses for project, assignee, priority and due date. A second
hotkey opens [Start chat](../chat.md) on the same capture instead. Its
dashboard window shows Today, the Calendar, the Inbox and Projects. On Android the dashboard is
the whole app. Only one small crate depends on the OS.

## At a glance

| | |
|---|---|
| Code | [`apps/edge`](../../apps/edge/) ([setup and development](../../apps/edge/README.md)) |
| Track | D (M3 capture, M6 dashboard) |
| Decisions | [0005](../adr/0005-mac-capture.md) capture on the Mac, [0009](../adr/0009-cross-platform-edge-app.md) cross-platform split and capture API, [0013](../adr/0013-dashboard-in-the-app.md) the dashboard in the app, [0014](../adr/0014-start-chat-from-a-capture.md) start chat from a capture |
| Talks to | the hub's `/v1` API and its event stream, with a per-device token |
| Status | macOS capture, form, offline queue, links, the dashboard and Start chat (T3) done; Android build to verify; Windows backend open; Hermes chats open |

## Crates

```mermaid
flowchart TB
  app["app/ (atrium-edge)<br/>Tauri shell: windows, commands, links;<br/>desktop: tray, hotkeys, chat popup"]
  ui["ui/<br/>dashboard (app.html), capture form (index.html),<br/>chat popup (chat.html)"]
  client["client/ (atrium-edge-client)<br/>dashboard store, write queue, live sync,<br/>capture queue, settings; hub API via atrium-client"]
  capture["capture/ (atrium-capture)<br/>Platform trait, trimming, clipboard fallback"]
  mac["macos/<br/>Accessibility API"]
  win["windows/ (planned)<br/>UI Automation"]
  app --> ui
  app --> client
  app --> capture
  capture --> mac
  capture -.-> win
```

Only `capture/`'s backends know the OS. Everything else builds and is
tested on Linux CI too; the Tauri app itself builds on macOS (`edge.yml`)
and for Android with the Android SDK.

## The dashboard

The UI never calls the hub. It calls Tauri commands (`dash_*` in
`app/src/dashboard.rs`) and listens to three events; the logic is in
`atrium-edge-client` ([ADR 0013](../adr/0013-dashboard-in-the-app.md)).

```mermaid
sequenceDiagram
  participant UI as UI (webview)
  participant S as Store (Rust)
  participant H as Hub
  UI->>S: dash_view("today")
  S-->>UI: cached view, at once
  S->>H: GET /v1/today, /v1/tasks, /v1/suggestions
  S--)UI: views:changed ["today"] if it differs
  UI->>S: dash_peek("today")
  UI->>S: dash_update_task(ref, {status: done})
  S--)UI: views:changed (shown at once, marked Saving)
  S->>H: PATCH /v1/tasks/{ref} with an idempotency key
  H--)S: task.changed / write.finished (SSE)
  S--)UI: write:settled, views:changed
  Note over S,H: unreachable: the write waits in queue/writes/ and is sent on reconnect
```

| View | Built from |
|---|---|
| `today` | `tasks.today`, `tasks.list` (yours, next 7 days), `suggestions.list` (count), `meetings.list` (today's schedule) |
| `calendar` | `meetings.list` (today and the next 13 days), `calendar.status` (calendars a New entry can go to) |
| `inbox` | `suggestions.list` (pending) |
| `projects` | `projects.list`, `tasks.list` (open, for counts) |
| `project:<id>` | `tasks.list?project=`, `knowledge.search` (background) |

- Unconfirmed writes are applied on top of the cached answers whenever a
  view is read, so a refresh does not undo them; a refused write is
  reverted by dropping it, and the UI shows the hub's reason.
- Hub events carry ids: a changed task is fetched with `tasks.get` and
  patched into every view that has it; a sync pass refetches the views
  that show that database; suggestion events refetch the Inbox.
- The task pane also reads the task's details from the hub when it opens
  (`dash_task_details`: `tasks.get`, `tasks.body` and `databases.get`).
  It shows the database's own status options, every other property with
  an editor for its type, and the page body as Markdown to edit (saved
  with its version) or, when Notion has blocks Markdown cannot hold, to
  read and add to ([ADR 0017](../adr/0017-rich-tasks.md)). Offline it
  shows the cached task and says what it could not read.
- Calendar entries are created, changed and deleted the same way
  (`dash_create_meeting`, `dash_update_meeting`, `dash_delete_meeting`): a
  new entry shows as a placeholder until the hub answers, and
  `meetings.changed` refetches Today and the Calendar. A token without
  `meetings:read` (an older pairing) gets the views without calendar
  entries; the Calendar says how to grant the scope
  ([calendars](calendar.md#access)).
- Phones close the event stream in the background; the app reconnects and
  refreshes when it comes back to the front.

### Pairing a device

On the VPS (see [deploy.md](../deploy.md#running-hub-commands-on-the-vps)):

```sh
atrium-hub token create pixel \
  --scope tasks:read --scope tasks:write:personal --scope tasks:write:work \
  --scope suggestions:review --scope capture --scope events --scope search \
  --scope meetings:read --scope meetings:write:personal --scope meetings:write:work \
  --qr http://hermes-live:7410
```

Scan the QR code with the phone's camera, or paste the
`atrium://pair?hub=…&token=…` link under **Connection**. The app checks the
hub and the token, then keeps the token in the keychain (macOS, Windows)
or in its private data folder (Android). The phone reaches the hub through
the Tailscale app.

## A capture, end to end

```mermaid
sequenceDiagram
  actor U as You
  participant E as Edge app
  participant H as Hub
  participant AI as AI router
  participant N as Notion
  U->>E: hotkey (Ctrl+Alt+T) on selected text
  E->>E: selection + 1,500 chars each side,<br/>app, window, URL (AX, or ⌘C fallback)
  E->>U: form opens at once
  E->>H: POST /v1/captures
  H->>AI: guess_task_properties
  AI-->>H: project, database, assignee, priority, due, title
  H-->>E: suggestion with guesses → fields fill in
  U->>E: edit, Submit
  E->>H: POST /v1/suggestions/{id}/accept
  H->>N: create task through the outbox
  Note over E,H: hub unreachable → the form uses cached lists<br/>and Submit queues locally, sent within a minute of reconnecting
```

Other ways in: the menu bar's **Capture selection**, `atrium://capture`
(for Raycast, Shortcuts, Stream Deck), `atrium://capture?text=…&url=…` with
given text, and `atrium://review` for the next pending suggestion.
`atrium://chat` and `atrium://chat?text=…` open [Start chat](../chat.md)
instead of the task form. On
Android, `atrium://capture?text=…` becomes a quick add.

## What capture can read

How much surrounding text an app exposes decides the quality of the
guesses. The [capture probe](../capture-probe.md) measures it per app and
holds the results table.

## Related

- [App README](../../apps/edge/README.md): setup, Android, signing, development, the fake hub
- [Hub](hub.md): the `/v1` capture routes and the outbox
- [AI and knowledge base](ai-kb.md): how the guesses are made
