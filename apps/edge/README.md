# Atrium app

The dashboard and the capture tool in one Tauri 2 app. On the desktop it is
a menu bar app: press the hotkey on selected text anywhere and get a
pre-filled "new task" form, or press the chat hotkey and start a T3 chat
about it ([docs/chat.md](../../docs/chat.md)), and open the dashboard window
(Today, Inbox, Tasks, Calendar, Review, projects) from the menu. On Android the dashboard is the
whole app. Tracks M3 and M6; see ADR 0005, 0009, 0013, 0014 and 0018, and
[docs/components/edge.md](../../docs/components/edge.md) for how it works.

| Crate | What | Builds on |
|---|---|---|
| `capture/` (`atrium-capture`) | reads the selection, surrounding text, app, window and URL; `probe` | any OS (backend: macOS) |
| `client/` (`atrium-edge-client`) | dashboard store, write queue and live sync; capture queue, settings; the hub API client comes from `crates/client` (`atrium-client`) | any OS |
| `app/` (`atrium-edge`) | Tauri shell: windows, commands, `atrium://` links; tray and hotkey on the desktop | macOS, Windows, Android |
| `ui/` | the dashboard (`app.html`, `app/`), the form (`index.html`) and the chat popup (`chat.html`); no build step | |
| `widget/macos/` | the Today widget (WidgetKit, SwiftUI) and the small library the app loads to reload it; `build.sh` | macOS 14, Swift (Command Line Tools) |
| `dev/fake_hub.py` | a fake hub with invented data, for development and the emulator | Python 3 |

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
after the first run) and Settings…, which opens the dashboard's Settings →
Capture and keys.

## The dashboard
Opening Atrium (Finder, Spotlight, or the menu bar → **Open Atrium**, or
`atrium://open`) shows the dashboard window; starting at login keeps it in
the menu bar. Keys: ⌘K search and commands, N new task, F the project
filter, J / K move, X done, S start or status, D date, T due today, P
priority, A assign, M move to another project, ⌘⌫ delete, 1–5 the
screens, ⌘Z undo, ⌘R refresh, Esc close (Settings → Capture and keys lists
them). A click on a task's status icon starts it, the next one finishes it, and
Shift-click steps back. A task dragged onto a project in the sidebar
moves there; the projects it cannot go to are greyed out (ADR 0019). A
click outside the pane closes it. Under 1100 px wide the sidebar
becomes an icon rail, under 700 px the phone layout. **Settings →
Connection** shows the hub, the last sync and changes waiting to be sent,
and pairs the device with a link from `atrium-hub token create … --qr`
(scopes in [docs/components/edge.md](../../docs/components/edge.md#pairing-a-device)).
Archiving a project is kept on the hub, so every device hides it
(ADR 0020). Project aliases, icons, colours and groups are kept in
`prefs.json` in the app's data folder for now (ADR 0018).

## Setup
1. **Hub and token**: `deploy/enable-capture-api.sh` from the Mac. It
   deploys a hub with the API, creates the token in the Mac keychain
   (`atrium` / `hub-token`, which the app reads), sets it and `me` /
   `timezone` on the VPS and prints what the form will offer.
2. **Tailnet**: the Mac must reach `hermes-live:7410` (Tailscale access
   policy, see docs/deploy.md).
3. **Settings**: the first run writes
   `~/Library/Application Support/dev.atrium.edge/edge.yaml`. Change it in
   the dashboard (menu bar → Settings…, or Settings → Capture and keys):
   the capture and chat hotkeys, how much text a capture reads, the Start
   chat models and T3 ([docs/chat.md](../../docs/chat.md#settings)), and
   the hub address under Connection. Changes apply at once.
4. **Accessibility**: allow Atrium in System Settings → Privacy & Security
   → Accessibility. The app asks on first run; Settings → Capture and keys
   shows whether it is allowed and opens System Settings.

## The Today widget
A desktop widget on macOS 14 and later, medium, large or extra large (ADR 0027, and
[how it works](../../docs/components/edge.md#the-today-widget)). It is a
WidgetKit extension, built with `swiftc` from the Command Line Tools, so
Xcode is not needed. `cargo tauri build` does not build it; embed it into
the built app, which also signs the app:
```sh
(cd apps/edge/app && cargo tauri build --bundles app)
apps/edge/widget/macos/build.sh embed target/release/bundle/macos/Atrium.app
```
`build.sh embed` puts `AtriumWidget.appex` into `Contents/PlugIns` and
`libAtriumWidget.dylib` into `Contents/Frameworks`, then signs the
extension (with `Widget.entitlements`), the library and the app, with
`APPLE_SIGNING_IDENTITY` or ad hoc.

To install, quit Atrium (menu bar → Quit), replace `/Applications/Atrium.app`
with the new one and open it. Its data folder and the keychain entry stay
as they are, so it keeps its pairing. Then check that macOS has registered
the widget: `pluginkit -m -p com.apple.widgetkit-extension | grep atrium`
should list `dev.atrium.edge.widget`. To add the widget, right-click the
desktop → **Edit Widgets…**, search for Atrium, and drag **Today** (in the size you want)
onto the desktop or into Notification Center.

- The extension is sandboxed and reads only
  `~/Library/Application Support/dev.atrium.edge/widget/`, where the app
  writes `today.json`. A build with another identifier (`dev.atrium.edge-dev`)
  shows "Open Atrium to connect", because its data is in another folder.
- `build.sh preview [today.json] [out-dir]` draws the widget to PNGs (light,
  dark and dimmed; each layout and state) without WidgetKit. With `-` it
  uses invented data. To try your own data,
  `cargo run -p atrium-edge-client --example widget -- ~/Library/Application\ Support/dev.atrium.edge > /tmp/today.json`
  prints the snapshot the app would write. It holds real task titles, so
  keep it out of the repository.
- The App Intents metadata (`Resources/Metadata.appintents`) is written by
  hand, since `appintentsmetadataprocessor` comes only with Xcode. Change
  it with the intents in `Sources/Intents.swift`; the build fails when an
  intent's type is missing from either.
- If the widget does not appear in the gallery, open Atrium once from
  Finder and run `pluginkit -a /Applications/Atrium.app/Contents/PlugIns/AtriumWidget.appex`.
  Its log is in Console under the process `AtriumWidget`, and `chronod`
  logs what WidgetKit does with it.

### On Android
The widget is part of the Android app (`gen/android/app/src/main/java/dev/atrium/edge/widget/`
and the `widget_*` resources), so every APK has it. Long-press the home
screen → **Widgets** → Atrium → **Today**. It shows "Open Atrium to
connect" until the app has run once paired and written its snapshot.

- To see what it reads: `adb shell run-as dev.atrium.edge cat widget/today.json`
  (a debug build; it holds real task titles). Taps not yet taken are in
  `widget/actions/`, a filter chosen on the widget in `widget/state.json`.
- Its log: `adb logcat -s AtriumWidget Atrium` (`Atrium` is Rust's log from
  a background refresh).
- The background refresh (ADR 0038) is the WorkManager job `RefreshWorker`,
  every 15 minutes; `adb shell dumpsys jobscheduler | grep dev.atrium.edge`
  shows when it runs next. WorkManager skips a periodic run forced early
  with `cmd jobscheduler run`, so to try it at once, stop the app
  (`adb shell am kill dev.atrium.edge` from the home screen) and tap a
  status icon on the widget: that asks for a run right away.
- After changing the layouts, remove the widget and add it again if the
  launcher keeps the old views.

## Android
Needs a JDK 17, the Android SDK (platform, build-tools) and the NDK, with
`JAVA_HOME`, `ANDROID_HOME` and `NDK_HOME` set, and the Rust targets
(`rustup target add aarch64-linux-android x86_64-linux-android`).
```sh
cd apps/edge/app
cargo tauri android dev           # on a running emulator or a phone
cargo tauri android build --debug --apk --target aarch64   # a debug APK to sideload
```
On Windows, keep the checkout path short (for example `C:/atrium`): the
Android build runs into Windows path length limits. Emulator builds there
work with Tauri CLI 2.12.4 and NDK 27.1 (`--target x86_64`); CI uses NDK 27.2.
The Android Studio project in `gen/android` is committed. After changing the
app identifier or upgrading Tauri, regenerate it (`rm -rf gen/android &&
cargo tauri android init`) and commit the result.
The launcher icon is an adaptive icon made from `icons/icon.svg`: the
foreground, background and monochrome layers are in `icons/android/`.
After changing the logo, regenerate it with
`cargo tauri icon icons/android/manifest.json -o /tmp/atrium-icons` and
copy `/tmp/atrium-icons/android/*` into `gen/android/app/src/main/res/`
(writing to `icons/` would replace the desktop icons too).
CI (`android.yml`) builds a signed release APK for phones on every change
on `main` and keeps it as the run's `atrium-android` artifact for 30 days.
It signs with the release key from the repository secrets
`ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD`; keep the
keystore, because an APK signed with another key will not install over it.
Pair the phone with a QR code from `token create --qr`. On the emulator,
run the fake hub on the host and pair with
`adb shell "am start -a android.intent.action.VIEW -d 'atrium://pair?hub=http%3A%2F%2F10.0.2.2%3A7411&token=dev'"`
(10.0.2.2 is the host as the emulator sees it; the outer quotes keep the
phone's shell from cutting the link at `&`).

## Develop
```sh
cargo run -p atrium-edge                      # unbundled; links need the .app
cargo install tauri-cli --version '^2' --locked
(cd apps/edge/app && cargo tauri build --debug --bundles app)
open target/debug/bundle/macos/atrium.app
```
Against a local hub without editing `edge.yaml`:
`open --env ATRIUM_EDGE_HUB_URL=http://127.0.0.1:7410 --env ATRIUM_EDGE_TOKEN=… target/debug/bundle/macos/atrium.app`

**Without the real hub:** `python3 apps/edge/dev/fake_hub.py` serves invented
tasks, projects and suggestions on port 7411, with live events. To keep a
dev build away from your real settings, queue and login item, give it its
own identifier:
```sh
python3 apps/edge/dev/fake_hub.py &
cd apps/edge/app && ATRIUM_EDGE_HUB_URL=http://127.0.0.1:7411 ATRIUM_EDGE_TOKEN=dev \
  cargo tauri dev --no-watch -c '{"identifier":"dev.atrium.edge-dev","productName":"Atrium Dev"}'
```
It adds an "Atrium Dev" login item on first run; turn it off in the menu
or delete `~/Library/LaunchAgents/Atrium Dev.plist`.

**In a browser**, without building the app: the example below serves `ui/`
and answers the UI's commands with the real `Dashboard` (cache, writes,
queue, live events), so every screen can be clicked through or scripted
at any width. Pairing and opening links are not available there.
```sh
python3 apps/edge/dev/fake_hub.py &      # --queued: see "Saving"; --many 250: past the 200 limit
cargo run -p atrium-edge-client --example browser -- http://127.0.0.1:7411 dev
open http://127.0.0.1:7420/app.html
```
In the fake hub, the "Team hiring" project is read-only and every change
to "Archive the old statements (locked page)" is refused, to see a
refused write revert. Stop it for a while to see the offline marks.

**The UI** is checked by TypeScript: `npx -p typescript@5.9.3 tsc -p apps/edge/ui`.
After an API change, regenerate its types:
`npx openapi-typescript@7.10.1 docs/api/openapi.json -o apps/edge/ui/types/api.d.ts`.

**Signing.** macOS ties the Accessibility permission to the code signature.
Tauri signs ad hoc by default, so every rebuild needs the permission granted
again. Create a self-signed code-signing certificate once (Keychain Access →
Certificate Assistant → Create a Certificate…, type "Code Signing", name
`atrium dev`) and build with `APPLE_SIGNING_IDENTITY="atrium dev"`. With an
Apple Developer ID, use that instead.

**Probe** (what can capture read in each app): see
[docs/capture-probe.md](../../docs/capture-probe.md).

Logs go to stderr (`RUST_LOG=atrium_edge=debug,atrium_capture=debug`).
