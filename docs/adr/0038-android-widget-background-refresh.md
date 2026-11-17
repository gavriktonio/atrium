# 0038: The Android widget refreshes in the background

Status: Accepted (2026-11-16), amends 0027

## Context
Under ADR 0027 the widget is only as current as the app. Only the app's
Rust side fetches from the hub, and on Android it runs only while the
activity has started in the process. Android freezes a cached app soon
after it leaves the screen and stops it later. From then on the widget
redraws its last snapshot and says "as of HH:MM" until the app is opened
again. Taps on its status icons and chips wait in `widget/` for the same
moment, so a task finished from the widget stays open in Notion. Anton
wants the widget to keep up without opening the app.

## Decision
- **A background job every 15 minutes.** `RefreshWorker` (WorkManager)
  runs while a Today widget is on the home screen, only with a network.
  The widget schedules it on each update and cancels it when the last
  widget is removed. WorkManager keeps the schedule across reboots and
  runs the job without the app's window. 15 minutes is the shortest
  period Android allows for background work. Anything faster needs a
  foreground service with a permanent notification, or push messages
  through Firebase, and neither is worth it for a widget.
- **Rust does the refresh, with or without the app.** The job calls
  `WidgetBridge.refresh(dataDir)`, a JNI function in the app's library,
  which it loads if the activity has not. When the app runs in the
  process, its own dashboard sends the queued writes and fetches Today,
  Tasks and Projects, and its widget loop takes the taps and writes the
  snapshot. Otherwise a dashboard opens over the same cache, write queue,
  settings, token and preferences, with no window. It takes the widget's
  taps and filter as the app would (`widget::refresh` in the client
  crate) and shows them, sends them, fetches, writes the snapshot, and
  closes. The job then draws every widget. A run gives up after 45
  seconds; the snapshot with the taps is written before it fetches.
- **A tap with the app not running asks for a run at once.** It used to
  wait for the next start. `WidgetBridge.wake()` now says whether the
  app's Rust side is running (loading the library alone is no longer the
  test). When it is not, the widget queues a one-off run of the same job.
  A tap during a run gets a run of its own after it.
- **Taps sent in the background are the app's writes.** They go through
  the dashboard's write queue with an idempotency key and wait on disk
  while the hub is out of reach, as taps in the app do.
- **Holds outlive the process.** A task finished from the widget keeps
  its place for 15 minutes, and a second tap takes it back. The holds are
  now kept in `widget/held.json`, so this works when the tap and the undo
  are taken by different runs.

## Consequences
- The widget is at most about 15 minutes behind the hub while the phone
  is in use. In Doze, Android defers the job to its maintenance windows,
  when the screen is off anyway.
- Apps with a widget on the home screen are not put in the restricted
  App Standby buckets, so the job runs on schedule. A phone maker's own
  battery saver can still stop it. Then the widget falls back to ADR
  0027: "as of", with taps sent at the next start.
- A background run and an app that starts during it can share the cache
  for a few seconds. Writes cannot be sent twice (idempotency keys), and
  the cache's files are replaced whole, so the worst case is a view
  fetched twice.
- The macOS widget is unchanged: the app runs in the menu bar there.
