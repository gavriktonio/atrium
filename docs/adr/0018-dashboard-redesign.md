# 0018: The dashboard redesign, and project settings kept on the device for now

Status: Accepted (2026-11-10). Builds on [0013](0013-dashboard-in-the-app.md).
Amended by [0019](0019-delete-move-and-app-settings.md): tasks can be
deleted and moved, a finished task leaves its section at once, and the
app's own settings are in the Settings screen. Amended by
[0020](0020-archived-projects-on-the-hub.md): archiving is kept on the
hub, for every device and agent.

## Context
The first dashboard (ADR 0013) showed Today, the Calendar, the Inbox and
Projects. It felt like a placeholder: no way to see other people's
tasks, to filter by project across screens, or to see the week as a
grid. The owner chose a direction and an interactive mockup was built
and reviewed in three rounds by independent reviewers (outside the
repository, since it holds real task titles). Its decisions and the
behaviour rules the reviews settled are binding for the build.

Some of what the design asks for needs the hub to change: project
display settings shared by every device, checklist counts on list rows,
each database's statuses as board columns, what "Still relevant" stores,
snooze, and a failed-save state fed from the outbox. The hub is not
redeployed with this change, and the app must work against the hub that
runs today.

## Decision

### The look and the screens
- **Look "Atrium"**: warm stone background, a green accent, the system
  serif for headings, white sheets of rows with the project's colour on
  the left edge; light and dark (System, or pinned in Settings). The
  tokens in `ui/tokens.css` keep their names, so the capture form, the
  chat popup and the probe take the new colours without other changes.
- **Three widths**, from the window's width only, never from whether a
  pane is open: the phone under 700 px (tabs, bottom sheets, 44 px hit
  areas), an icon rail to 1100 px, the full sidebar above. The pane docks
  from 1180 px (on Today only where two columns still fit), otherwise it
  lies over the list; on Calendar it lies over the grid on the side away
  from the open entry's day.
- **Screens**: Today as a Briefing (a summary strip, the day as a
  timeline beside the task sections, stacked when narrow), Tasks across
  every project (Mine / Others / Everyone, one Filter menu, one Display
  menu, list or board), Calendar (Week with hours and due tasks in the
  all-day row, Month as a grid, Agenda), Inbox, Review, project pages,
  Settings, ⌘K and the New task sheet with its typed line
  (`by fri !high @ana #project`).
- **The project filter** sits at the top of every screen and works on
  accounts, groups and projects. It never changes without a message with
  Undo; opening a project outside it adds that project.
- **No task ids** anywhere in the UI.
- **Undo**: every action message stays seven seconds and has Undo; ⌘Z
  walks back through the last actions. Undo is the inverse write through
  the hub's existing operations (so through its outbox and audit log).
  Where the hub has no inverse, the write is held back until the message
  goes:
  - Accepting or dismissing a suggestion is sent after seven seconds
    (`hold_ms`); Undo cancels it unsent (`dash_cancel`). A held write is
    not saved to disk, so quitting in those seconds drops it and the
    suggestion stays in the Inbox.
  - A created task cannot be deleted through the API: Undo marks it
    cancelled. A deleted calendar entry is created again. A priority
    cannot be cleared, so setting one on a task without a priority has no
    Undo (the message says so).
- **Mine** is a task assigned to you, or (a setting, on by default) an
  unassigned task in a writable project without a people field, which is
  what personal databases look like.
- A task finished here stays in its list, struck through, until
  midnight (a setting); one finished elsewhere goes to Done.

### What the app reads
All through `atrium-edge-client`, from operations the running hub has:
- `tasks`: every open task, everyone's. `tasks.list` stops at 200, so it
  is read one account at a time, and an account the hub cuts is read
  again one project at a time. When a list still cannot be read whole (a
  project over 200, or tasks without a project in a cut account) the
  view says `truncated` and the screens say so.
- `review`: `tasks.review` for every project (flags, counts, people, and
  what was finished in the last 14 days). A project the hub will not
  review is listed, not fatal.
- `month:YYYY-MM`: calendar entries for a month, with a week's margin on
  each side, for the grids and the agenda.
- Today is no longer narrowed to the user: the Briefing filters the
  `tasks` view by Mine / Others / Everyone.
- New task writes `tasks.create` directly (it used to make a capture for
  the Inbox).

### Project settings live on the device, behind an interface
Aliases, icons, colours, groups and archiving, and the display settings,
are kept in `prefs.json` in the app's data folder (`FilePrefs`). The UI
sees only `dash_prefs` / `dash_save_prefs` and a `kept` field that says
where they live; the Rust side reads them through the `PrefsStore`
trait. Sharing them across devices needs a small preferences API on the
hub (a catalog operation, a named migration, the OpenAPI file); a
hub-backed `PrefsStore` can then replace the file without touching the
UI, falling back to the file when the hub does not have the operation.
Settings says that the choices are kept on this device for now.

### Left for the hub
- Checklist counts on rows (lists carry no bodies; the pane shows them).
- Each database's own statuses as board columns (the board uses
  Atrium's statuses; a card shows its database's name for its status).
- "Still relevant" in Review lasts for the session.
- Snooze, and a "Not sent · Retry" state from the outbox.

## Consequences
- More requests per refresh: `tasks` is one `tasks.list` per account (and
  per project when cut), `review` one `tasks.review` per project. Review
  is not refetched per sync pass, only when opened and on reconnect.
- Project settings differ between the Mac and the phone until the hub
  stores them.
- `apps/edge/client/examples/browser.rs` serves the UI to a browser with
  the real client logic behind it, so the screens can be checked at any
  width without building the app; `dev/fake_hub.py` has enough invented
  data for every screen.
