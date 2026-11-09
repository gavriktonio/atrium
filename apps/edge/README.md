# Edge app

The menu bar app: press the hotkey on selected text anywhere and get a
pre-filled "new task" form. Track M3; see ADR 0005 and ADR 0009.

| Crate | What | Builds on |
|---|---|---|
| `capture/` (`atrium-capture`) | reads the selection, surrounding text, app, window and URL; `probe` | any OS (backend: macOS) |
| `client/` (`atrium-edge-client`) | offline queue, settings; the hub API client comes from `crates/client` (`atrium-client`) | any OS |
| `app/` (`atrium-edge`) | Tauri shell: tray, hotkey, `atrium://` links, form window | macOS, Windows |
| `ui/` | the form (no build step) | |

## How a capture works
1. The hotkey (default `Ctrl+Alt+T`) reads the selection and up to 1,500
   characters on each side through the Accessibility API, or falls back to
   ⌘C (the clipboard is restored).
2. The form opens at once. The app sends the capture to the hub
   (`POST /v1/captures`), which guesses project, database, assignee,
   priority, due date and title, and the fields fill in. The assignee list
   stays greyed out until a project is chosen, then offers only the people
   the project's task databases can take (a Notion people property needs
   the person's user in that workspace).
3. Submit sends the edited task (`POST /v1/suggestions/{id}/accept`); the hub
   writes it to Notion through the outbox. Dismiss and Save for later keep
   or drop the suggestion.
4. If the hub is unreachable, the form uses the last known lists and Submit
   saves the task in the local queue. It is sent within a minute of the hub
   coming back, with a notification.

Other ways in: the menu bar icon → **Capture selection** (the frontmost
app keeps its selection while the menu is open), `atrium://capture`
(capture the selection, for Raycast, Shortcuts or a Stream Deck button),
`atrium://capture?text=…&url=…&title=…&app=…` (capture given text) and
`atrium://review` (open the next pending suggestion). The menu also has
Review pending, Send queued captures, **Test capture in an app…** (see
[docs/capture-probe.md](../../docs/capture-probe.md)), Open at login (on
after the first run) and Settings.

## Setup
1. **Hub and token**: `deploy/enable-capture-api.sh` from the Mac. It
   deploys a hub with the API, creates the token in the Mac keychain
   (`atrium` / `hub-token`, which the app reads), sets it and `me` /
   `timezone` on the VPS and prints what the form will offer.
2. **Tailnet**: the Mac must reach `hermes-live:7410` (Tailscale access
   policy, see docs/deploy.md).
3. **Settings**: the first run writes
   `~/Library/Application Support/dev.atrium.edge/edge.yaml` (tray →
   Settings…): `hub_url`, `hotkey`, `context_chars`, `selection_chars`.
4. **Accessibility**: allow Atrium in System Settings → Privacy & Security
   → Accessibility (the app asks on first run).

## Develop
```sh
cargo run -p atrium-edge                      # unbundled; links need the .app
cargo install tauri-cli --version '^2' --locked
(cd apps/edge/app && cargo tauri build --debug --bundles app)
open target/debug/bundle/macos/atrium.app
```
Against a local hub without editing `edge.yaml`:
`open --env ATRIUM_EDGE_HUB_URL=http://127.0.0.1:7410 --env ATRIUM_EDGE_TOKEN=… target/debug/bundle/macos/atrium.app`

**Signing.** macOS ties the Accessibility permission to the code signature.
Tauri signs ad hoc by default, so every rebuild needs the permission granted
again. Create a self-signed code-signing certificate once (Keychain Access →
Certificate Assistant → Create a Certificate…, type "Code Signing", name
`atrium dev`) and build with `APPLE_SIGNING_IDENTITY="atrium dev"`. With an
Apple Developer ID, use that instead.

**Probe** (what can capture read in each app): see
[docs/capture-probe.md](../../docs/capture-probe.md).

Logs go to stderr (`RUST_LOG=atrium_edge=debug,atrium_capture=debug`).
