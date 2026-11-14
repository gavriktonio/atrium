# 0009: A cross-platform edge app, and the capture API

Status: Accepted (2026-11-08). Extends [0005](0005-mac-capture.md); its suggestions are amended by [0030](0030-inbox-items.md).

## Context
ADR 0005 put capture in a Mac menu bar app. A Windows PC is in daily use
too, and the same "add as task" should work there later. The capture form
also needs the hub to guess fields and write to Notion, but the hub had only
`/health`.

## Decision

### The edge app is split by what depends on the OS
```
apps/edge/
  capture/  atrium-capture: the Platform trait, fallback order, trimming,
            the clipboard fallback, and one backend per OS (macos/ now,
            windows/ later). `probe` shows what a backend can read.
  client/   atrium-edge-client: hub API client, offline queue, settings,
            cached form options. No UI, no OS code.
  app/      atrium-edge: the Tauri 2 shell (tray, hotkey, links, window).
  ui/       the form (HTML, CSS, JavaScript with @ts-check), same on every OS.
```
- A backend only answers "what is selected, what is around it, which app
  and window is this". Everything else is shared and tested on any OS.
- macOS reads with the Accessibility API (`AXValue` + `AXSelectedTextRange`
  for text fields; text markers for web content in Safari, Chrome and
  Electron apps), then falls back to ⌘C with the clipboard saved and
  restored.
- Windows will use UI Automation (`TextPattern`: selection and the range
  around it), with Ctrl+C as the fallback. Its first step is the same probe
  run per app as on the Mac.
- Tauri already covers the tray, global hotkey, `atrium://` links (deep-link
  plugin, which registers the scheme on Windows too) and notifications.
  The hub token lives in the OS keychain (`keyring`: macOS Keychain,
  Windows Credential Manager).
- CI builds the Tauri app on macOS only (`edge.yml`); the Linux job
  excludes `atrium-edge` but still builds and tests `capture` and `client`.

### The capture API comes before M4
A minimal `/v1` API lands with M3 (contracts in `atrium_core::api`):
`form-options`, `captures` (→ a suggestion with guesses), `suggestions`
list/get, `accept` and `dismiss`. One bearer token (`hub.api_token_env`)
guards it; M4 replaces it with scoped tokens and adds the rest.
- Guessing and Notion writes stay on the hub: no secrets on laptops.
- Accept writes through the outbox (key `suggestion:<id>:create_task`), so
  it is idempotent, retried and audited. The hub now flushes the outbox
  every minute.
- The hub keeps the project registry, the writable task databases and the
  people directory (from Notion users) in SQLite, refreshed every 30
  minutes, so the form works from the last known lists.
- Each suggestion keeps the AI's guess next to the submitted draft, as
  material for the evaluation set (anonymised before it is committed).

### Deferred
- The macOS Services / right-click entry: Tauri has no API for it and it
  needs AppKit code. The hotkey and `atrium://capture` cover Raycast,
  Shortcuts, Alfred and Stream Deck in the meantime.
- Windows capture backend.

## Consequences
- The workspace denies `unsafe`; the macOS backend allows it in its own
  module only, for the HIServices calls.
- Accessibility permission is tied to the app's code signature. Ad-hoc
  signed builds lose it on every rebuild, so local builds should be signed
  with a stable identity (see `apps/edge/README.md`).
