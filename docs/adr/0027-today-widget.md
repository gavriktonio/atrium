# 0027: The Today widget

Status: Accepted (2026-11-13), builds on 0013, 0018 and 0022, amended by 0038

## Context

A widget family was designed and reviewed (Now, Today, Briefing, Bar). Only
**Today** goes ahead, as a medium widget on macOS and later a 4×2 widget on
Android. It shows the day beside the tasks that matter now, steps a task
from its status icon, and filters by project and by whose tasks they are.

The app is signed ad hoc (or with a self-signed certificate), so it has no
signing team. That rules out an App Group, which is the usual way for an
app and its widget to share files. A WidgetKit extension must be
sandboxed. This Mac has the Command Line Tools but not Xcode, so App
Intents metadata cannot be extracted at build time.

## Decision

- **Rust decides what the widget shows.** `atrium_edge_client::widget`
  builds a snapshot from the same cached views and preferences the
  dashboard reads, using the rules of the Today screen (`today.js`,
  `model.js`): which tasks are overdue, due today, in progress or up next;
  their order (always in that group order); the project filter; Mine
  (`mineRule`); and which calendar entries show (the calendar switches,
  long background entries). The snapshot holds every filter's board for
  Mine and for Everyone, so a filter tap needs no round trip. The widget
  (SwiftUI) only draws it, as ADR 0013 asks of every UI.
- **Files in the app's data folder.** The app writes `widget/today.json`.
  The widget writes `widget/state.json` (a filter chosen on it, until the
  app takes it) and `widget/actions/*.json` (status-icon taps). The sandboxed extension reaches only `widget/`,
  through a `temporary-exception.files.home-relative-path` entitlement. That
  works with ad-hoc signing, where an App Group does not. With a signing
  team, an App Group could replace it.
- **Taps are the app's writes.** A status-icon tap runs an App Intent in
  the extension, which writes the tap and posts a Darwin notification. The
  app then makes the change with `Dashboard::update_task`, so it is shown
  at once, sent with an idempotency key and queued while offline, as a
  click in the window is. Until the app takes the tap, the widget draws it
  over the snapshot. A task finished from the widget keeps its place,
  struck through, for 15 minutes, and a second tap takes it back. A parent
  task's icon opens the task instead.
- **Reloads.** WidgetKit accepts a reload only from the containing app's
  process, so a small Swift library (`libAtriumWidget.dylib`, in
  `Contents/Frameworks`) is loaded at run time. It calls `WidgetCenter` and
  listens for the Darwin notification. The app asks for a reload when what
  the widget shows changes, at most every 20 seconds. A tap gets one at
  once. Changes that only move the sync time do not count.
- **Built without Xcode.** `apps/edge/widget/macos/build.sh` compiles the
  extension and the library with `swiftc`, copies the hand-written intent
  metadata (checked against the binary's type names), embeds both in
  `Atrium.app` and signs the app. Interactive widgets need macOS 14.
- **Filters on the widget.** "Edit Widget" cannot give each widget its own
  choice without a configuration intent, so two tap-to-cycle chips replace
  the mockup's Inbox count. One cycles Everything → each account → each
  group of projects → Everything. The other switches between Mine and
  Everyone. A dropdown was asked for: a widget cannot show a menu, and the
  "Edit Widget" picker needs that configuration intent, so the chips stay
  until Xcode is available to build it.
- **One filter for the app and the widgets** (added the same day; it
  replaces a filter of the widget's own). The window's project filter
  and Today's Mine / Others / Everyone (now kept in the preferences, as
  `ui.todayScope`) are the filter every widget shows; the snapshot names
  it. A chip tap writes `state.json` and posts the Darwin notification;
  the widget draws the choice at once, and the app saves it to the
  preferences (the window follows with `prefs:changed`) and removes the
  file once the snapshot names it. A filter the window picked project by
  project shows on the widget as a step of its own, `custom`. A change
  in the window reloads the widget at once, without the 20-second wait.
- **Three sizes on macOS** (added the same day): medium, large and extra
  large, picked in the widget gallery. The snapshot carries the first
  eight tasks; each layout shows as many as fit the height macOS really
  gives it, which is smaller than the nominal sizes and differs by
  display. Large puts the next three entries side by side above the
  tasks, extra large a day column of five entries beside them. Without
  entries left, every size shows the tasks across its width.

- **Android** (added 2026-11-14): a home-screen widget, 4×2 by default
  and resizable, from the same snapshot and the same files. It is an
  `AppWidgetProvider` in Kotlin (`gen/android/…/widget/`) that runs in the
  app's own process, so it reads `widget/` in the app's data folder
  directly; there is no sandbox to cross. Rust asks for a redraw by
  writing `widget/reload`, which a `FileObserver` started with the
  activity answers. A tap writes its file as on macOS, then calls
  `WidgetBridge.wake()`, a JNI function the Rust library exports, in place
  of the Darwin notification. The widget keeps the process awake for six
  seconds after a tap, so the write can reach the hub before Android
  freezes the cached app. The layout follows the width and height Android
  gives it: the day column beside the tasks when entries are left and it
  is wide enough, else the tasks across the width; as many rows as fit.
  There is no countdown: Android does not redraw a widget every minute,
  so entries show their times, and the widget is drawn again when an
  entry starts or ends (an inexact alarm) and every 30 minutes.

## Consequences

- The widget is as current as the app: while the app is not running, it
  shows the last snapshot, and after 30 minutes without the hub it says
  "as of HH:MM". Taps made while the app is closed are taken when it
  starts. (On Android, ADR 0038 adds a background refresh every 15
  minutes, which also takes those taps.)
- The rules exist twice, in JavaScript for the window and in Rust for the
  widget. The Rust copy has tests; a change to Today's rules must change
  both.
- The intent metadata is hand-written, so a renamed intent or parameter
  must be changed there too. The build script fails when the two disagree.
- Choosing a single project with "Edit Widget" is not built: it needs a
  configuration intent with a query, which means more hand-written
  metadata.
- On Android, Rust runs only while the app's process has started its
  activity. When Android has stopped the app, the widget still draws a
  tap or a filter over its last snapshot, and the app takes it when it
  next starts.
