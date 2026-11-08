# 0005: Capture on the Mac

Status: Accepted (2026-11-08)

Goal: "Add as task" behaves the same everywhere (OpenWhispr, Notion, the
browser, any app), using the selected text **plus the text around it**.

Decision: a **lifehub edge app of our own** (menubar, always running) is the
main capture surface. Raycast is optional.

Why not Raycast as the core:
- `getSelectedText()` returns only the selection, not the surrounding
  context, the app, the window or the URL.
- Raycast extensions cannot run persistently or react to system events, so
  the OpenWhispr watcher and notifications need a daemon anyway.
- Its UI is limited to Raycast components, and it adds a dependency.

How the edge app captures:
- Global hotkey → Accessibility API: the focused element's `AXSelectedText`,
  `AXSelectedTextRange` and `AXValue` (the surrounding text), plus the
  frontmost app, the window title and `AXDocument`/URL.
- Electron/Chromium apps (Notion, OpenWhispr, Chrome) expose their web
  content tree once `AXManualAccessibility`/`AXEnhancedUserInterface` is set.
  This needs an early spike to validate.
- Fallback: simulated ⌘C with clipboard save and restore, for the selection
  only.
- Optional browser extension for richer page context.

Capture entry points (more can be added):
- hotkey on selected text (the first target)
- `lifehub://capture?...` URL scheme, so Raycast, Shortcuts, Alfred and
  Stream Deck all work
- a macOS Services / right-click "Add to lifehub" item
- clipboard, drag-and-drop onto the menubar icon, screenshot OCR, OpenWhispr
  dictation

A Raycast extension can come later as a thin launcher surface (search tasks,
Today list, trigger capture) that calls the hub API or the URL scheme.
