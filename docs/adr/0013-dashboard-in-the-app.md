# 0013: The dashboard is the Atrium app, on the desktop and Android

Status: Accepted (2026-11-09). Builds on [0009](0009-cross-platform-edge-app.md)
and [0012](0012-connection-layer-and-code-mode.md); replaces the PWA planned
in [0006](0006-language-and-stack.md) for the dashboard.

## Context
M6 planned a web dashboard (a PWA served by the hub). It should be a real
app instead, on the Mac, the Windows PC and the phone (an Android phone
first). Options weighed: Tauri 2, Slint, Dioxus, SwiftUI with a Rust
core, Flutter, Expo. The edge app is already Tauri 2, with the hub client,
the offline queue and the settings in OS-free Rust crates. The dashboard
is mostly lists and forms, so it does not need its own renderer.

## Decision

### One app, built from `apps/edge`
- The desktop app keeps the tray, the hotkey and the capture form, and
  gains a dashboard window (tray → Open Atrium, `atrium://open`, or
  opening the app; starting at login stays in the menu bar). The Dock icon
  shows while the window is open.
- On Android the dashboard is the whole app. `app/src/lib.rs` has one
  `run()` for both; tray, hotkey, login item and the capture form are
  behind `cfg(desktop)`. Text handed over with `atrium://capture?text=…`
  becomes a quick add on the phone.
- The crate keeps its name (`atrium-edge`) for now.

### The UI never calls the hub
The UI (`ui/app.html`) calls Tauri commands and listens to events.
Rust owns the token, the cache, the event stream and the write queue, so
that logic is written once, in `atrium-edge-client`, and tested on Linux:

- **Views** (`today`, `inbox`, `projects`, `project:<id>`) are built from
  `/v1` operations and cached as one JSON file each. A command answers
  from the cache at once and refreshes in the background; a changed view
  arrives as `views:changed`.
- **Writes** (task updates, accept, dismiss, quick add) show at once: the
  store applies unconfirmed writes on top of the cached answers whenever a
  view is read, so a refresh does not undo them and a refused write is
  reverted by dropping it. Each carries an idempotency key
  (`app:<os>:<uuid>`), the capture's client id, or the suggestion id.
- **Offline**, writes wait in `queue/writes/` (one file each, sent in
  order on reconnect; refused ones are kept as `.failed.json`).
- **Live**: one task keeps `GET /v1/events` open. Events carry ids, so the
  store refetches only what changed (`tasks.get` for a changed task, the
  views that show a database after a sync pass, the Inbox for
  suggestions). `write.finished` settles writes the hub's outbox retried.
  Without the `events` scope it refreshes every minute. Phones close the
  stream in the background; the app reconnects when it comes back.

### UI tech
No bundler, like the capture form: ES modules with `@ts-check`. Preact
with htm, vendored as one file (`ui/vendor/preact-htm.js`), because the
lists re-render on live events. Types come from `docs/api/openapi.json`
(`ui/types/api.d.ts`, openapi-typescript); CI runs `tsc` and checks the
generated file is current. Wide windows get a sidebar and a detail pane;
below 760 px (phones, narrow windows) tabs and pushed screens, with the
Android back button popping them.

### Pairing
`atrium-hub token create <name> --scope … --qr <hub-url>` prints an
`atrium://pair?hub=…&token=…` link and its QR code. Opening the link (or
pasting it under Connection) checks the hub and the token, then stores the
token: in the keychain on macOS and Windows, in a file in the app's
private data folder on Android, and `hub_url` in `edge.yaml`. The phone
reaches the hub through the Tailscale app; requests go through Rust, not
the webview.

### Hub changes
Only one: `tasks.update` takes `assignees` (replace the list; empty clears
it), so people can be changed from the dashboard.

## Consequences
- `apps/web` (the PWA placeholder) is removed.
- The same code runs on four platforms; Android builds need the Android
  SDK, NDK and a JDK (`cargo tauri android init`, then `android build`).
- Push notifications while the app is closed need a hub sender (APNs/FCM)
  and their own ADR; until then notifications come only while it runs.
- A share-sheet target and a home-screen widget on Android are native
  add-ons for later.
- `apps/edge/dev/fake_hub.py` serves invented data for developing and
  testing the app without the real hub.
