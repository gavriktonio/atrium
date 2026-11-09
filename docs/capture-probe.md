# Capture probe: what each app exposes

The M3 test from the roadmap. `probe` reads the selection the way the edge
app does and prints what each method returned. Run it once per app and fill
in the table. If the surrounding text is missing in an app we care about,
that decides what to build next (a browser extension, an app-specific
reader, or living with the clipboard fallback there).

## Run it from the menu bar
1. Click the Atrium icon in the menu bar → **Test capture in an app…**.
2. Within 5 seconds, switch to the app and select a sentence in the middle
   of a longer text. Wait.
3. A window shows what was read. Press **Test another app** and repeat for
   each app in the table.
4. Press **Copy results**. It copies the results rows (counts only) for
   the table below and, for each capture, the full text the model gets: the
   user prompt the hub renders from it, then the system prompt and answer
   schema once. That text holds what you selected; paste only the rows into
   this file. When the hub is unreachable you get the capture payload
   instead.

The capture form (the hotkey) has the same thing for one capture:
**Debug context** copies the model's input and the hub's suggestion.

Atrium needs Accessibility permission (System Settings → Privacy & Security
→ Accessibility); it asks on first run.

## Or from a terminal
```sh
cargo build -p atrium-capture --bin probe
./target/debug/probe --delay 5              # --attributes lists every AX attribute
./target/debug/probe --delay 5 --clipboard  # also try the ⌘C fallback
./target/debug/probe --delay 5 --tree       # dump the AX elements around the selection
```
The terminal app then needs the Accessibility permission itself.

The first capture in an Electron or Chromium app turns on its accessibility
tree and waits 250 ms. If that run shows nothing, run it again.

## What the output means
- `[value]`: the focused element gave its whole text and the selected
  range (text fields, native editors, some web editors).
- `[markers]`: web content (Safari, Chrome, Electron) gave the selection as a
  text-marker range; the text before and after comes from the document.
- `[selected-text]`: only the selected text, no context.
- `tree around the selection start` (`--tree`, and always in the menu
  bar test): the accessibility elements near where the selection begins,
  with role, description, title and value. Elements whose description or
  title shows up in the captured text without being visible (checkbox
  labels, avatars) are what capture should skip. It holds the text on
  screen: do not paste it into this file.
- `what the edge app would send`: the trimmed result (1,500 characters each
  side by default).

## Results

Checked on: macOS __, Atrium `__`.

| App | Bundle id | Method | Selection | Before | After | URL | Notes |
|---|---|---|---|---|---|---|---|
| OpenWhispr (note view) | | | | | | | |
| OpenWhispr (editing) | | | | | | | |
| Notion (desktop) | | | | | | | |
| Notion (in Chrome) | | | | | | | |
| Chrome (article) | | | | | | | |
| Safari (article) | | | | | | | |
| Mail (reading) | | | | | | | |
| TextEdit / Notes | | | | | | | |
| T3 Code / VS Code | | | | | | | |
| Slack / Discord | | | | | | | |

Seen during development: the probe reads T3 Code (Electron, `AXTextArea`
with text-marker attributes) and Finder through the same code path.

## Related

- [Edge app](components/edge.md): how capture works
- [ADR 0005](adr/0005-mac-capture.md), [ADR 0009](adr/0009-cross-platform-edge-app.md): why it reads the selection this way
