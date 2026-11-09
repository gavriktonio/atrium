# Edge app

The edge app is the menu bar app on the Mac (Windows later). Press the
hotkey on selected text anywhere and a pre-filled "new task" form opens,
with the hub's guesses for project, assignee, priority and due date. It is
built with Tauri 2 and split so that only one small crate depends on the OS.

## At a glance

| | |
|---|---|
| Code | [`apps/edge`](../../apps/edge/) ([setup and development](../../apps/edge/README.md)) |
| Track | D (M3) |
| Decisions | [0005](../adr/0005-mac-capture.md) capture on the Mac, [0009](../adr/0009-cross-platform-edge-app.md) cross-platform split and capture API |
| Talks to | the hub's `/v1` API with a token from the OS keychain |
| Status | macOS capture, form, offline queue and `atrium://` links done; probe results and the Windows backend open |

## Crates

```mermaid
flowchart TB
  app["app/ (atrium-edge)<br/>Tauri shell: tray, hotkey, links, window"]
  ui["ui/<br/>the form: HTML, CSS, JS (@ts-check)"]
  client["client/ (atrium-edge-client)<br/>offline queue, settings;<br/>hub API via atrium-client"]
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
tested on Linux CI too; the Tauri app itself builds on macOS (`edge.yml`).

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

## What capture can read

How much surrounding text an app exposes decides the quality of the
guesses. The [capture probe](../capture-probe.md) measures it per app and
holds the results table.

## Related

- [Edge app README](../../apps/edge/README.md): setup, signing, development
- [Hub](hub.md): the `/v1` capture routes and the outbox
- [AI and knowledge base](ai-kb.md): how the guesses are made
