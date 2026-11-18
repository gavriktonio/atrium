#!/usr/bin/env python3
"""A fake Atrium hub for developing and testing the app without the real one.

Serves the `/v1` operations the app uses (docs/api/openapi.json) from
invented example data kept in memory, including the live event stream, so
the dashboard can be clicked through on a desktop or an Android emulator:

    python3 apps/edge/dev/fake_hub.py              # http://0.0.0.0:7411
    python3 apps/edge/dev/fake_hub.py --port 7500

Desktop:  ATRIUM_EDGE_HUB_URL=http://127.0.0.1:7411 ATRIUM_EDGE_TOKEN=dev cargo run -p atrium-edge
Emulator: pair with  atrium://pair?hub=http%3A%2F%2F10.0.2.2%3A7411&token=dev
          (10.0.2.2 is the host machine as seen from the Android emulator)

Any bearer token is accepted except `refuse`, which gets 401 (to test
pairing errors), and `nocal`, which may not read calendars (403 on
/v1/meetings, as an older token). The "Team hiring" project is read-only,
so its writes are refused (409). Calendars: a Notion "Team calendar"
(work) and a Google "Personal" calendar with one invitation that cannot be
edited, with entries over about five weeks. "Archive the old statements
(locked page)" is writable, but the hub refuses every change to it.
Tasks have sizes and sub-items (ADR 0022): parent tasks with nested
subtasks, one whose subtasks are all done, a Feature without subtasks, and
the Orbit and hiring databases without either (no `size_field`,
`subtask_field`). Some tasks are blocked by others (ADR 0028), in the same
databases: one by an open task that waits for another (a chain), one marked
blocked whose blocker is done. The Atrium database has properties Atrium
does not map, among them Waiting On, marked as `waiting_on` (ADR 0032).

    --queued     task writes answer "queued" and finish a few seconds later
                 (write.finished), to see the "Saving" mark
    --many N     add N filler tasks to one project, to go past the 200-task
                 limit of tasks.list

Nothing here is real data.
"""

import argparse
import hashlib
import json
import queue
import re
import threading
import time
import uuid
from datetime import date, datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlparse

TODAY = date.today()


def day(n):
    return (TODAY + timedelta(days=n)).isoformat()


def now():
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def ago(days, hours=0):
    t = datetime.now(timezone.utc) - timedelta(days=days, hours=hours)
    return t.isoformat().replace("+00:00", "Z")


OPTS = argparse.Namespace(queued=False, many=0)


def container(account, db):
    return {"connector": "notion", "account": account, "container_id": db}


PEOPLE = [
    {"id": "alex", "name": "Alex Doe"},
    {"id": "ana", "name": "Ana Lind"},
    {"id": "sam", "name": "Sam Okafor"},
    {"id": "priya", "name": "Priya Raman"},
    {"id": "jonas", "name": "Jonas Berg"},
    {"id": "mei", "name": "Mei Chen"},
]
ME = "alex"

# id, name, account, database id, writable, people (empty: the database has
# no people field, as personal ones usually do)
PROJECTS = [
    ("atrium", "Atrium", "personal", "d1", True, []),
    ("flat", "Flat move", "personal", "d2", True, ["alex", "ana"]),
    ("garden", "Allotment", "personal", "d5", True, []),
    ("money", "Household finances", "personal", "d6", True, []),
    ("northwind", "Northwind app", "work", "d3", True, ["alex", "sam", "priya", "mei"]),
    ("orbit", "Orbit research platform", "work", "d7", True, ["alex", "jonas", "mei"]),
    ("hiring", "Team hiring", "work", "d4", False, ["alex", "priya"]),
]
PROJ = {p[0]: p for p in PROJECTS}
# Archived projects (projects.update): hidden from every read unless asked
# for with include_archived or named.
ARCHIVED = set()


def hidden(q):
    """The projects a read leaves out."""
    get = lambda k: q.get(k, [None])[0]
    return set() if get("include_archived") == "true" or get("project") else ARCHIVED
# Databases with a project property (personal ones without people, as if
# they shared one tasks database): their tasks can move to another project
# in the same account. The others belong to their project.
MOVABLE = {"atrium", "garden", "money"}
# Databases whose mapping has Size and sub-items (ADR 0022).
SIZED = {"atrium", "flat", "garden", "money", "northwind"}

SIMPLE = [
    {"name": "Not started", "status": "todo", "group": "To-do", "color": "default"},
    {"name": "In progress", "status": "in_progress", "group": "In progress", "color": "blue"},
    {"name": "Blocked", "status": "blocked", "group": "In progress", "color": "red"},
    {"name": "Done", "status": "done", "group": "Complete", "color": "green"},
    {"name": "Cancelled", "status": "cancelled", "group": "Complete", "color": "gray"},
]
TEAM = [
    {"name": "Backlog", "status": "todo", "group": "To-do", "color": "default"},
    {"name": "To do", "status": "todo", "group": "To-do", "color": "gray"},
    {"name": "In progress", "status": "in_progress", "group": "In progress", "color": "blue"},
    {"name": "In review", "status": "in_progress", "group": "In progress", "color": "purple"},
    {"name": "Waiting for feedback", "status": "blocked", "group": "In progress", "color": "orange"},
    {"name": "Done", "status": "done", "group": "Complete", "color": "green"},
    {"name": "Won't do", "status": "cancelled", "group": "Complete", "color": "gray"},
]
STATUSES = {"northwind": TEAM, "orbit": TEAM}
PREFIX = {"atrium": "ATR", "flat": "FLAT", "garden": "GARD", "money": "MON", "northwind": "NW", "orbit": "ORB", "hiring": "HIRE"}


def statuses(project):
    return STATUSES.get(project, SIMPLE)


def db_ref(project_id):
    _, _, account, db, _, _ = PROJ[project_id]
    return f"notion:{account}:{db}"


TASKS = {}
BODIES = {}
# Sub-items: a task's subtasks in order, and its parent (both by ref).
KIDS = {}
PARENT = {}
# Dependencies: the refs each task is blocked by, in order.
BLOCKERS = {}
CREATED = {}  # idempotency key -> ref, so a retried create makes no second task


def add_task(title, project, due, **kw):
    n = len(TASKS) + 1
    _, _, account, _, writable, people = PROJ[project]
    ref = f"{db_ref(project)}:t{n}"
    status = kw.get("status", "todo")
    option = kw.get("option") or next((o["name"] for o in statuses(project) if o["status"] == status), None)
    TASKS[ref] = {
        "ref": ref,
        "key": f"{PREFIX[project]}-{sum(1 for t in TASKS.values() if t['project'] == project) + 1}",
        "title": title,
        "status": status,
        "status_option": option,
        "priority": kw.get("priority", "medium"),
        "due": due,
        "project": project,
        "assignees": kw.get("assignees", [ME] if people else []),
        "account": account,
        "writable": writable,
        "url": f"https://www.notion.so/example-{n}",
        "updated_at": kw.get("updated", now()),
        "properties": kw.get("properties", {}),
    }
    if kw.get("size"):
        TASKS[ref]["size"] = kw["size"]
    if kw.get("parent"):
        attach(ref, kw["parent"])
    if "body" in kw:
        BODIES[ref] = kw["body"]
    if "thread" in kw:
        TASKS[ref]["thread"] = {"thread_id": "mcp:dev", "link": "https://app.t3.codes/threads/dev/mcp%3Adev",
                                "model": kw["thread"], "started_at": ago(1), "started_by": "mac"}
    return ref


def attach(ref, parent, at=None):
    """Makes `ref` a subtask of `parent` (at the end, or at index `at`)."""
    detach(ref)
    kids = KIDS.setdefault(parent, [])
    kids.insert(len(kids) if at is None else at, ref)
    PARENT[ref] = parent


def detach(ref):
    p = PARENT.pop(ref, None)
    if p:
        KIDS[p] = [k for k in KIDS.get(p, []) if k != ref]


def closed(t):
    return t["status"] in ("done", "cancelled")


def kids_of(ref, path=()):
    return [TASKS[k] for k in KIDS.get(ref, []) if k in TASKS and k not in path]


def tally(t, path=()):
    """Done and all at the ends of the tree (the hub's TaskProgress)."""
    path = path + (t["ref"],)
    kids = kids_of(t["ref"], path)
    if not kids:
        return (int(closed(t)), 1)
    d = n = 0
    for k in kids:
        a, b = tally(k, path)
        d, n = d + a, n + b
    return (n if closed(t) else d, n)


def progress(t):
    kids = kids_of(t["ref"], (t["ref"],))
    if not kids:
        return None
    pairs = [tally(k, (t["ref"],)) for k in kids]
    return {"done": sum(a for a, _ in pairs), "total": sum(b for _, b in pairs)}


def next_of(t, path=()):
    path = path + (t["ref"],)
    open_ = [k for k in kids_of(t["ref"], path) if not closed(k)]
    pick = next((k for k in open_ if k["status"] == "in_progress" and not kids_of(k["ref"])), None) or (open_[0] if open_ else None)
    if pick and kids_of(pick["ref"]):
        return next_of(pick, path) or pick
    return pick


def link(ref):
    t = TASKS.get(ref)
    if not t:
        return {"ref": ref, "title": ""}
    out = {"ref": ref, "key": t["key"], "title": t["title"], "status": t["status"]}
    for k in ("size", "due"):
        if t.get(k):
            out[k] = t[k]
    if progress(t):
        out["progress"] = progress(t)
    return out


def blocking(ref):
    """The tasks blocked by `ref` (the other side of BLOCKERS)."""
    return [r for r, bs in BLOCKERS.items() if ref in bs]


def waits(t):
    """Whether a task it is blocked by is still open."""
    return any(b in TASKS and not closed(TASKS[b]) for b in BLOCKERS.get(t["ref"], []))


def shown(t):
    """A task as the hub answers with it: with its parent, subtasks, progress and next one,
    and the tasks it is blocked by and blocking."""
    out = dict(t)
    ref = t["ref"]
    # Every property the database has, empty ones as null, as the hub reads them.
    db = database(db_ref(t["project"]))
    # Waiting On stays an ordinary property, though the database marks it.
    out["properties"] = {**{q["name"]: None for q in db["properties"] if q.get("field") in (None, "waiting_on")},
                         **t["properties"]}
    if BLOCKERS.get(ref):
        out["blocked_by"] = [link(b) for b in BLOCKERS[ref]]
        if waits(t):
            out["blocked"] = True
    if blocking(ref):
        out["blocking"] = [link(b) for b in blocking(ref)]
    if ref in PARENT:
        out["parent"] = link(PARENT[ref])
    if KIDS.get(ref):
        out["subtasks"] = [link(k) for k in KIDS[ref]]
        out["progress"] = progress(t)
        n = None if closed(t) else next_of(t)
        if n:
            out["next"] = link(n["ref"])
    return out


def above(ref):
    """The tasks above `ref`, nearest first."""
    out = []
    while ref in PARENT and PARENT[ref] not in out and len(out) < 32:
        ref = PARENT[ref]
        out.append(ref)
    return out


def by_ref_or_key(r):
    r = (r or "").strip()
    return TASKS.get(r) or next((t for t in TASKS.values() if t["key"].lower() == r.lower()), None)


# Personal: no people field, so these are yours unassigned.
add_task("Write ADR 0013: the Atrium app", "atrium", day(0), status="in_progress", priority="high", thread="Opus",
         body="Draft is in the repo.\n\n- [x] Context\n- [x] Decision\n- [ ] Consequences\n- [ ] Link it from the index")
add_task("Try the Android build on the emulator", "atrium", day(2), updated=ago(3),
         body="## Steps\n\n<callout icon=\"💡\">\nThe emulator reaches the hub at <u>10.0.2.2</u>, not "
              "<span color=\"red\">localhost</span>.\n</callout>\n\n1. Start the fake hub\n2. Run "
              "`cargo tauri android dev`\n\n<toggle>\nIf the build fails\n\n- [ ] Check the NDK version\n"
              "- [ ] Clear `gen/android`\n</toggle>\n\n| Device | Result |\n| --- | --- |\n| Pixel 8 | works |\n\n"
              "$$\nt_{build} \\approx 4\\,\\text{min}\n$$\n\n<bookmark source=\"https://v2.tauri.app\">Tauri docs</bookmark>\n\n"
              "Due <date start=\"2026-11-13\" />, ask <mention url=\"user://0123456789abcdef0123456789abcdef\">@Priya</mention>.\n")
add_task("Set up Tailscale on the phone", "atrium", None, priority="low", updated=ago(40))
add_task("Rotate the hub's backup key", "atrium", None, priority="high", updated=ago(20),
         properties={"Context": ["Computer"], "Type": "Chore", "Earliest Start": day(2), "Waiting On": "The new key from the VPS host"})
add_task("Sketch the weekly review screen", "atrium", None, status="in_progress", updated=ago(18))
add_task("Read the SQLite WAL notes", "atrium", None, priority="low", updated=ago(2))
add_task("Clean up old cache folders", "atrium", None, status="done", updated=ago(0, 2))
add_task("Fix the tray icon in dark mode", "atrium", None, status="done", updated=ago(3))
add_task("Book movers for the 28th", "flat", day(-1), priority="urgent", assignees=["alex", "ana"])
add_task("Call the bank about the deposit", "flat", day(0))
add_task("Order shelves for the hallway", "flat", day(6), priority="low", assignees=["ana"])
add_task("Measure the bedroom for the wardrobe", "flat", None, assignees=["ana"], updated=ago(9))
add_task("Cancel the old internet contract", "flat", day(12), priority="high", assignees=[])
add_task("Pack the books", "flat", None, status="in_progress", assignees=["alex", "ana"], updated=ago(1))
add_task("Sow the broad beans", "garden", day(-4), priority="medium", updated=ago(12))
add_task("Fix the shed door", "garden", None, priority="low", updated=ago(45))
add_task("Order seed potatoes", "garden", day(9))
add_task("Pay the allotment fee", "money", day(-2), priority="urgent", updated=ago(6))
add_task("Send the invoices to the accountant", "money", day(0), priority="high")
add_task("Compare home insurance quotes", "money", None, priority="high", status="blocked", updated=ago(16),
         body="Waiting for the second quote.\n\n- [x] Ask three insurers\n- [ ] Compare the excess")
add_task("File the October receipts", "money", day(3))
add_task("Close the old savings account", "money", None, status="cancelled", updated=ago(2))
# Writable, but every change to it is refused, as when Notion locks a page.
add_task("Archive the old statements (locked page)", "money", day(5), priority="low")
# Work: people fields.
add_task("Send Northwind the sprint demo recording", "northwind", day(-3), priority="high", updated=ago(4))
add_task("Review Sam's onboarding PR", "northwind", day(0), status="in_progress", option="In review",
         properties={"Estimate": 2, "Sprint": "Sprint 14"},
         body="## Checklist\n\n- [x] Read the description\n- [x] Run it locally\n- [ ] Leave comments\n\nLinks: [the PR](https://example.org/pr/12)")
add_task("Draft the Q1 roadmap for Northwind", "northwind", day(4), priority="high", assignees=["alex", "sam"],
         properties={"Estimate": 5, "Sprint": "Sprint 15"})
add_task("Staging API keys from Northwind IT", "northwind", None, status="blocked", option="Waiting for feedback",
         priority="high", assignees=["sam"], updated=ago(21))
add_task("Fix login redirect on Android", "northwind", day(1), status="in_progress", priority="urgent", assignees=["priya"])
add_task("Write release notes for 2.4", "northwind", day(5), assignees=["mei"])
add_task("Profile the dashboard query", "northwind", None, status="in_progress", assignees=["sam"], updated=ago(15))
add_task("Decide on the analytics vendor", "northwind", None, priority="high", assignees=[], updated=ago(33))
add_task("Rename the billing events", "northwind", None, priority="low", assignees=["mei"], option="Backlog", updated=ago(50))
add_task("Ship the offline banner", "northwind", None, status="done", assignees=["priya"], updated=ago(1))
add_task("Update the API client", "northwind", None, status="done", assignees=["alex"], updated=ago(0, 5))
add_task("Plan the pilot interviews", "orbit", day(2), priority="high", assignees=["alex", "jonas"],
         body="Page: Interview notes\n\nThis body has a sub-page, so it is read-only here.")
add_task("Clean the survey export", "orbit", day(-1), assignees=["mei"])
add_task("Compare the two sampling methods", "orbit", None, status="in_progress", assignees=["jonas"], updated=ago(4))
add_task("Book the lab for December", "orbit", day(8), priority="low", assignees=["alex"])
add_task("Draft the ethics form", "orbit", None, assignees=["alex"], updated=ago(31))
add_task("Summarise the literature notes", "orbit", None, status="done", assignees=["jonas"], updated=ago(6))
add_task("Prepare the interview loop for the Android role", "hiring", day(0), assignees=["alex", "priya"])
add_task("Read-only: send the take-home to the candidate", "hiring", day(1), assignees=["priya"])
add_task("Write the job post for the data role", "hiring", None, status="in_progress", assignees=["alex"], updated=ago(17))


# Sizes on some plain tasks, and parent tasks with subtasks (ADR 0022).
for title, size in [("Call the bank about the deposit", "quick"), ("Sketch the weekly review screen", "session"),
                    ("Set up Tailscale on the phone", "quick"), ("Order seed potatoes", "quick"),
                    ("Draft the Q1 roadmap for Northwind", "session"), ("Fix login redirect on Android", "session"),
                    ("File the October receipts", "quick"), ("Compare home insurance quotes", "session")]:
    next(t for t in TASKS.values() if t["title"] == title)["size"] = size
offline = add_task("Offline mode for the phone", "atrium", None, status="in_progress", priority="high", size="feature",
                   updated=ago(1), body="What the phone does without the hub.\n\n- [ ] Decide how long the cache lives\n"
                   "- [ ] Ask whether photos should queue too\n\nNotes on the design go here.")
add_task("Cache the last views", "atrium", None, status="done", size="session", parent=offline, updated=ago(5))
add_task("Queue writes while offline", "atrium", None, status="in_progress", size="session", parent=offline, updated=ago(1))
add_task("Show an offline banner", "atrium", day(3), size="quick", parent=offline)
sync = add_task("Sync again on reconnect", "atrium", None, size="session", parent=offline)
add_task("Notice the network coming back", "atrium", None, size="quick", parent=sync)
add_task("Replay the queue in order", "atrium", day(0), size="quick", parent=sync, priority="high")
add_task("Test with flight mode", "atrium", None, status="blocked", size="quick", parent=offline)
add_task("Redesign the settings screen", "atrium", None, size="feature", priority="low", updated=ago(8))
kitchen = add_task("Pack the kitchen", "flat", day(5), size="quick", assignees=["alex", "ana"])
add_task("Wrap the glasses", "flat", None, status="done", size="quick", parent=kitchen, assignees=["ana"])
add_task("Label the boxes", "flat", None, size="quick", parent=kitchen)
add_task("Tape the drawers shut", "flat", day(4), size="quick", parent=kitchen)
beds = add_task("Plan the garden beds", "garden", None, status="in_progress", size="session", updated=ago(2))
add_task("Measure the plot", "garden", None, status="done", size="quick", parent=beds, updated=ago(3))
add_task("Draw the layout", "garden", None, status="done", size="quick", parent=beds, updated=ago(1))
release = add_task("Ship release 2.4", "northwind", day(6), status="in_progress", priority="high", size="feature",
                   assignees=["alex", "mei"])
add_task("Freeze the strings", "northwind", None, status="done", size="quick", parent=release, assignees=["mei"])
attach(next(t["ref"] for t in TASKS.values() if t["title"] == "Write release notes for 2.4"), release)
smoke = add_task("Smoke-test on Android", "northwind", day(5), size="session", parent=release, assignees=["priya"])
# Dependencies (ADR 0028): blocked by an open task, and marked blocked though its blocker is done.
by_title = lambda title: next(t["ref"] for t in TASKS.values() if t["title"] == title)
BLOCKERS[by_title("Replay the queue in order")] = [by_title("Notice the network coming back")]
# A chain: the network notice itself waits for the banner.
BLOCKERS[by_title("Notice the network coming back")] = [by_title("Show an offline banner")]
TASKS[by_title("Replay the queue in order")]["properties"]["Waiting On"] = "A test phone from IT"
BLOCKERS[by_title("Test with flight mode")] = [by_title("Cache the last views")]
BLOCKERS[smoke] = [by_title("Fix login redirect on Android"), by_title("Freeze the strings")]


def capture_origin(text, app, before="", after=""):
    return {
        "kind": "capture",
        "selection": text,
        "context_before": before or None,
        "context_after": after or None,
        "app_name": app,
        "bundle_id": None,
        "window_title": None,
        "url": None,
        "method": "accessibility",
        "captured_at": now(),
    }


def guess(field, value, confidence, reason=None):
    return {"field": field, "value": value, "confidence": confidence, "reason": reason, "alternatives": []}


def suggestion(title, project, origin, guesses, due=None, priority=None, assignees=None):
    sid = str(uuid.uuid4())
    return sid, {
        "id": sid,
        "action": {
            "action": "create_task",
            "title": title,
            "target": container(PROJ[project][2], PROJ[project][3]) if project else None,
            "status": None,
            "priority": priority,
            "due": due,
            "project": project,
            "assignees": assignees or [],
            "body": None,
            "source_link": None,
        },
        "origin": origin,
        "guesses": guesses,
        "status": "pending",
        "created_at": now(),
    }


SUGGESTIONS = dict(
    [
        suggestion(
            "Ask Northwind IT for the staging API keys",
            "northwind",
            capture_origin(
                "can you ping their IT about the staging keys again before Thursday?",
                "Slack",
                "Sam: ",
                " they went quiet",
            ),
            [guess("project", "northwind", 0.92), guess("assignees", ["alex"], 0.88),
             guess("due", day(3), 0.74, "before Thursday"), guess("priority", "high", 0.55)],
            due=day(3),
            priority="high",
            assignees=["alex"],
        ),
        suggestion(
            "Send the meeting notes to Jonas",
            "orbit",
            {"kind": "meeting", "note_id": "note-1", "event_id": None},
            [guess("project", "orbit", 0.95, "from an Orbit meeting"), guess("due", day(1), 0.8, "by tomorrow"),
             guess("assignees", ["alex"], 0.9, "named in the note")],
            due=day(1),
            priority="medium",
            assignees=["alex"],
        ),
        suggestion(
            "Renew the bike insurance",
            "money",
            capture_origin("your bike insurance ends on the 30th", "Mail", "Hello, ", ". Renew online."),
            [guess("project", "money", 0.71), guess("due", day(18), 0.6, "ends on the 30th")],
            due=day(18),
            priority="low",
        ),
        suggestion(
            "Update the roadmap after ADR 0013 merges",
            "atrium",
            {"kind": "agent", "client": "claude-code"},
            [],
            priority="low",
            assignees=["alex"],
        ),
    ]
)

# Inbox items beyond the suggestions above (ADR 0030): one email asking
# for two things, and the Skipped log.
EMAIL = {"kind": "email", "message_id": "m-lease", "account": "personal", "from": "Mara Lind",
         "subject": "Lease renewal", "excerpt": "Could you send the signed lease back by Friday, and does Thursday at 10 work for the inspection?"}
EXTRA = {}
SKIPPED = [
    {"id": 1, "account": "personal", "message_id": "m-news", "thread_id": None, "from": "Garden Weekly",
     "subject": "Ten bulbs to plant before the frost", "reason": "newsletter", "received_at": None,
     "created_at": now(), "promoted": None},
    {"id": 2, "account": "personal", "message_id": "m-bank", "thread_id": None, "from": "Bank",
     "subject": "Your statement is ready", "reason": "notification", "received_at": None,
     "created_at": now(), "promoted": None},
]


def item_of(s):
    """A suggestion as an inbox item."""
    o = s["origin"]
    key = f"agent:{o['client']}" if o["kind"] == "agent" else f"email:{o.get('account')}:{o['message_id']}" if o["kind"] == "email" else f"{o['kind']}:{s['id']}"
    return {"id": s["id"], "kind": "suggestion", "title": s["action"]["title"], "action": s["action"], "source": o,
            "source_key": key, "guesses": s["guesses"],
            "state": {"pending": "ready", "accepted": "done"}.get(s["status"], s["status"]),
            "snoozed_until": s.get("snoozed_until"), "added_by": "dev", "created_at": s["created_at"]}


def extra_items():
    """The email's two items, made once there are tasks and calendars."""
    if not EXTRA and TASKS:
        ev = str(uuid.uuid4())
        EXTRA[ev] = {"id": ev, "kind": "suggestion", "title": "Flat inspection with Mara",
                     "action": {"action": "create_event", "title": "Flat inspection with Mara",
                                "calendar": CALENDARS[0]["ref"], "start": f"{day(4)}T10:00:00+00:00",
                                "end": f"{day(4)}T11:00:00+00:00", "attendees": []},
                     "source": EMAIL, "source_key": "email:personal:m-lease", "guesses": [], "state": "ready",
                     "added_by": "rules", "created_at": now()}
        # Two meeting notes: yesterday's standup, matched to its entry (none
        # on a weekend), and a call no calendar has.
        standup = next((m for m in MEETINGS.values() if m["title"] == "Northwind standup" and m["start"] == at(-1, 9, 30)), None)
        for note_id, title, start, meeting in (
            ("note-2", "Northwind standup", at(-1, 9, 31), standup),
            ("note-3", "Call with the plumber", at(-1, 17, 0), None),
        ):
            nid = str(uuid.uuid4())
            EXTRA[nid] = {"id": nid, "kind": "meeting_note", "title": title,
                          "note": {"note_id": note_id, "title": title, "started_at": start, "minutes": 14,
                                   "people": ["Sam", "Priya"] if meeting else [],
                                   "meeting": meeting and meeting["ref"], "meeting_title": meeting and meeting["title"],
                                   "meeting_url": meeting and meeting["url"],
                                   "summary": "## Outcome\n\n- Ship the release on Thursday\n- Sam sends the berth prices by Friday"},
                          "source": {"kind": "meeting", "note_id": note_id, "event_id": None},
                          "source_key": f"note:{note_id}", "guesses": [], "state": "ready",
                          "steps": {"pushed_at": None, "processing_since": None, "processed_at": None, "made": 0},
                          "added_by": "edge", "created_at": now()}
        # What processing the standup found, quoting its summary.
        prices = str(uuid.uuid4())
        EXTRA[prices] = {"id": prices, "kind": "suggestion", "title": "Get the berth prices from Sam",
                         "action": {"action": "create_task", "title": "Get the berth prices from Sam", "status": "todo",
                                    "project": "northwind", "due": day(4), "assignees": []},
                         "source": {"kind": "meeting", "note_id": "note-2", "event_id": None,
                                    "excerpt": "Sam sends the berth prices by Friday"},
                         "source_key": "note:note-2", "guesses": [], "state": "ready",
                         "added_by": "pi", "created_at": now()}
        ref = list(TASKS)[0]
        ch = str(uuid.uuid4())
        EXTRA[ch] = {"id": ch, "kind": "suggestion", "title": TASKS[ref]["title"],
                     "action": {"action": "update_task", "task": ref, "change": {"due": day(5), "priority": "high"}},
                     "source": EMAIL, "source_key": "email:personal:m-lease", "guesses": [], "state": "ready",
                     "added_by": "rules", "created_at": now()}
    return [x for x in EXTRA.values() if x["state"] == "ready"]


def inbox_changed(item_id, state):
    emit({"type": "inbox.changed", "id": item_id, "state": state, "account": None})


EVENTS = []  # one queue per open event stream
LOCK = threading.Lock()


def emit(event):
    with LOCK:
        for q in EVENTS:
            q.put(event)


# Hand-off machines (ADR 0025): two stand-ins; a job asked of one starts
# two seconds later.
REPOS = {"atrium": {"repo": "github.com/example/atrium", "base": "main"}}
MACHINES = [
    {"id": "mac-1", "label": "Dev Mac", "os": "macos", "online": True,
     "models": [{"label": "Opus"}, {"label": "Sol"}],
     "places": [{"repo": "github.com/example/atrium", "path": "/Users/dev/Projects/atrium"}]},
    {"id": "pc-1", "label": "Dev PC", "os": "windows", "online": True,
     "models": [{"label": "Opus"}, {"label": "Sonnet"}],
     "places": [{"repo": "github.com/example/atrium", "path": "D:\\Projects\\atrium"}]},
]
JOBS = {}


def machines():
    out = []
    for m in MACHINES:
        out.append({**m, "seen_at": now(), "active_at": now()})
    return {"machines": out}


def run_job(job_id):
    time.sleep(2)
    j = JOBS[job_id]
    t = TASKS[j["task"]]
    j["state"] = "started"
    j["thread"] = {"thread_id": f"mcp:{job_id}", "link": f"https://app.t3.codes/threads/dev/mcp%3A{job_id}",
                   "model": j["model"], "machine": j["machine_label"], "started_at": now(), "started_by": "dev"}
    t["thread"] = j["thread"]
    emit({"type": "handoff.changed", "job": job_id, "machine": j["machine"], "state": "started",
          "task": j["task"], "account": t["account"]})
    task_changed(j["task"])


def task_changed(ref):
    t = TASKS[ref]
    emit({"type": "task.changed", "account": t["account"], "database": ref.rsplit(":", 1)[0], "task": ref})


def form_options():
    return {
        "projects": [
            {"id": p[0], "name": p[1], "targets": [container(p[2], p[3])], "people": p[5]}
            for p in PROJECTS if p[4] and p[0] not in ARCHIVED
        ],
        "targets": [{"target": container(p[2], p[3]), "name": "Tasks", "project": p[1]}
                    for p in PROJECTS if p[4] and p[0] not in ARCHIVED],
        "people": PEOPLE,
        "me": ME,
        "refreshed_at": now(),
    }


def projects(include_archived=True):
    shown = [p for p in PROJECTS if include_archived or p[0] not in ARCHIVED]
    return {
        "projects": [
            {"id": p[0], "name": p[1], "account": p[2], "databases": [db_ref(p[0])], "people": p[5],
             "archived": p[0] in ARCHIVED, **({"repo": REPOS[p[0]]} if p[0] in REPOS else {})}
            for p in shown
        ],
        "databases": [
            {"ref": db_ref(p[0]), "name": f"{p[1]} · Tasks", "account": p[2], "project": p[0],
             "writable": p[4], "project_field": p[4] and p[0] in MOVABLE,
             "people": p[5] if p[4] else [], "key_prefix": PREFIX[p[0]],
             "size_field": p[4] and p[0] in SIZED, "subtask_field": p[4] and p[0] in SIZED,
             "dependency_field": p[4] and p[0] in SIZED,
             "statuses": statuses(p[0])}
            for p in shown
        ],
        "people": PEOPLE,
        "me": ME,
    }


def database(ref):
    p = next((p for p in PROJECTS if db_ref(p[0]) == ref), None)
    if not p:
        return None
    props = [
        {"name": "Name", "type": "title", "field": "title", "writable": p[4]},
        {"name": "Status", "type": "status", "field": "status", "writable": p[4],
         "options": [{"name": o["name"], "color": o["color"]} for o in statuses(p[0])]},
        {"name": "Priority", "type": "select", "field": "priority", "writable": p[4]},
        {"name": "Due", "type": "date", "field": "due", "writable": p[4]},
    ]
    if p[5]:
        props.append({"name": "Assignee", "type": "people", "field": "assignee", "writable": p[4]})
    if p[0] in SIZED:
        props += [
            {"name": "Size", "type": "select", "field": "size", "writable": p[4],
             "options": [{"name": n, "color": "default"} for n in ("Quick", "Session", "Feature")]},
            {"name": "Parent item", "type": "relation", "field": "parent", "writable": p[4]},
            {"name": "Sub-items", "type": "relation", "field": "subtasks", "writable": p[4]},
            {"name": "Blocked by", "type": "relation", "field": "blocked_by", "writable": p[4]},
            {"name": "Blocking", "type": "relation", "field": "blocking", "writable": p[4]},
        ]
    if p[0] == "atrium":
        # As in a personal Tasks database: a few properties Atrium does not map.
        props += [
            {"name": "Context", "type": "multi_select", "writable": p[4],
             "options": [{"name": n, "color": "default"} for n in ("Computer", "Home", "Errand", "Call")]},
            {"name": "Type", "type": "select", "writable": p[4],
             "options": [{"name": n, "color": "default"} for n in ("Feature", "Bug", "Chore")]},
            {"name": "Earliest Start", "type": "date", "writable": p[4]},
            {"name": "Waiting On", "type": "rich_text", "field": "waiting_on", "writable": p[4]},
        ]
    if p[0] in ("northwind", "orbit"):
        props += [
            {"name": "Estimate", "type": "number", "writable": p[4]},
            {"name": "Sprint", "type": "select", "writable": p[4],
             "options": [{"name": n, "color": "default"} for n in ("Sprint 14", "Sprint 15", "Sprint 16")]},
            {"name": "Created", "type": "created_time", "writable": False},
        ]
    return {**next(d for d in projects()["databases"] if d["ref"] == ref), "properties": props}


def open_task(t):
    return t["status"] not in ("done", "cancelled")


def listed(t):
    """Lists leave the other properties out, as the hub does."""
    return {k: v for k, v in shown(t).items() if k != "properties"}


def list_tasks(q):
    get = lambda k: q.get(k, [None])[0]
    out = [t for t in TASKS.values() if get("include_done") == "true" or open_task(t)]
    out = [t for t in out if t["project"] not in hidden(q)]
    for k in ("project", "account"):
        if get(k):
            out = [t for t in out if t[k] == get(k)]
    if get("assignee"):
        who = ME if get("assignee") == "me" else get("assignee")
        out = [t for t in out if who in t["assignees"]]
    if get("due_on_or_after"):
        out = [t for t in out if t["due"] and t["due"] >= get("due_on_or_after")]
    if get("due_on_or_before"):
        out = [t for t in out if t["due"] and t["due"] <= get("due_on_or_before")]
    if get("text"):
        out = [t for t in out if get("text").lower() in t["title"].lower()]
    if get("size"):
        out = [t for t in out if t.get("size") == get("size")]
    if get("top_level") == "true":
        out = [t for t in out if t["ref"] not in PARENT]
    if get("blocked") in ("true", "false"):
        out = [t for t in out if waits(t) == (get("blocked") == "true")]
    if get("parent"):
        p = by_ref_or_key(get("parent"))
        order = KIDS.get(p["ref"], []) if p else []
        out = sorted((t for t in out if t["ref"] in order), key=lambda t: order.index(t["ref"]))
        return {"tasks": [listed(t) for t in out], "truncated": False}
    out.sort(key=lambda t: t["updated_at"], reverse=True)
    out.sort(key=lambda t: (t["due"] is None, t["due"] or ""))
    limit = min(int(get("limit") or 50), 200)
    return {"tasks": [listed(t) for t in out[:limit]], "truncated": len(out) > limit}


def edited_days(t):
    return (datetime.now(timezone.utc) - instant(t["updated_at"])).days


def review(q):
    get = lambda k: q.get(k, [None])[0]
    project = get("project")
    if project not in PROJ:
        return None
    stale, idle, done_days = int(get("stale_days") or 30), int(get("idle_days") or 14), int(get("done_days") or 14)
    has_people = bool(PROJ[project][5])
    mine = [t for t in TASKS.values() if t["project"] == project]
    opened = [t for t in mine if open_task(t)]
    flagged = []
    for t in opened:
        w = []
        e = edited_days(t)
        if t["due"] and t["due"] < day(0):
            w.append("overdue")
        if e >= stale:
            w.append("stale")
        if has_people and not t["assignees"]:
            w.append("unassigned")
        if t["priority"] in ("urgent", "high") and e >= idle:
            w.append("idle_priority")
        if t["status"] == "in_progress" and e >= idle:
            w.append("idle_in_progress")
        if t["status"] == "blocked" or waits(t):
            w.append("blocked")
        if t["status"] == "blocked" and BLOCKERS.get(t["ref"]) and not waits(t):
            w.append("unblocked")
        if w:
            flagged.append({**listed(t), "warnings": w})
    people = {}
    for t in opened:
        for a in t["assignees"]:
            p = people.setdefault(a, {"person": a, "open": 0, "in_progress": 0})
            p["open"] += 1
            p["in_progress"] += t["status"] == "in_progress"
    done = sorted((t for t in mine if not open_task(t) and edited_days(t) < done_days),
                  key=lambda t: t["updated_at"], reverse=True)
    count = lambda s: sum(1 for t in opened if ("blocked" if waits(t) else t["status"]) == s)
    return {
        "project": project, "date": day(0), "stale_days": stale, "idle_days": idle, "done_days": done_days,
        "counts": {"open": len(opened), "todo": count("todo"), "in_progress": count("in_progress"),
                   "blocked": count("blocked"), "no_status": 0, "no_due": sum(1 for t in opened if not t["due"]),
                   "unassigned": sum(1 for f in flagged if "unassigned" in f["warnings"])},
        "people": sorted(people.values(), key=lambda p: -p["open"]),
        "flagged": flagged, "recently_done": [listed(t) for t in done[:50]],
        "recently_done_truncated": len(done) > 50,
    }


def body_of(ref):
    md = BODIES.get(ref, "")
    editable = "Page: " not in md
    return {"ref": ref, "markdown": md, "editable": editable,
            "reason": None if editable else "it has a sub-page, which Markdown cannot hold",
            "version": hashlib.sha1(md.encode()).hexdigest()[:12]}


# ---- Calendars (ADR 0016) ----

LOCAL = datetime.now().astimezone().tzinfo


def at(n, hh, mm=0):
    """An instant: day n at hh:mm in this machine's time, as UTC."""
    local = datetime.combine(TODAY + timedelta(days=n), datetime.min.time()).replace(hour=hh, minute=mm, tzinfo=LOCAL)
    return local.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


CALENDARS = [
    {"ref": "notion:work:cal1", "name": "Team calendar", "account": "work", "connector": "notion",
     "project": "northwind", "timezone": "Europe/Amsterdam", "writable": True,
     "fields": ["kind", "project", "attendees", "location"], "meetings": 0,
     "last_success_at": now(), "last_error": None, "last_error_at": None},
    {"ref": "google:personal:you@example.org", "name": "Personal", "account": "personal", "connector": "google",
     "project": None, "timezone": "Europe/Amsterdam", "writable": True, "fields": ["location"], "meetings": 0,
     "last_success_at": now(), "last_error": None, "last_error_at": None},
]
CAL = {c["ref"]: c for c in CALENDARS}
MEETINGS = {}


def instant(iso):
    """An RFC 3339 instant; `Z` too, which fromisoformat reads only from Python 3.11."""
    return datetime.fromisoformat(iso.replace("Z", "+00:00"))


def utc_day(iso):
    return instant(iso).astimezone(LOCAL).date().isoformat()


def add_meeting(title, cal, start, end, all_day=False, **kw):
    n = len(MEETINGS) + 1
    ref = f"{cal}:m{n}"
    c = CAL[cal]
    if all_day:
        first, last = start, end
        start = f"{first}T00:00:00Z"
        end = (date.fromisoformat(last) + timedelta(days=1)).isoformat() + "T00:00:00Z"
    else:
        first = utc_day(start)
        last = utc_day((instant(end) - timedelta(seconds=1)).isoformat())
    MEETINGS[ref] = {
        "ref": ref, "title": title, "start": start, "end": end, "all_day": all_day,
        "start_date": first, "end_date": last, "kind": kw.get("kind"),
        "project": kw.get("project", c["project"]), "attendees": kw.get("attendees", []),
        "location": kw.get("location"), "account": c["account"], "calendar": cal,
        "calendar_name": c["name"], "writable": kw.get("writable", True),
        "url": kw.get("url", f"https://www.notion.so/meeting-{n}"), "updated_at": now(),
    }
    return ref


for n in range(-7, 29):
    if (TODAY + timedelta(days=n)).weekday() < 5:
        add_meeting("Northwind standup", "notion:work:cal1", at(n, 9, 30), at(n, 9, 45), kind="meeting",
                    attendees=["alex", "sam", "priya"])
add_meeting("Sprint review", "notion:work:cal1", at(0, 15), at(0, 16), kind="meeting", location="Room Atlas")
add_meeting("Office day", "google:personal:you@example.org", at(0, 9), at(0, 17), url="https://calendar.google.com/e0")
add_meeting("Lunch with Ana", "google:personal:you@example.org", at(0, 12, 30), at(0, 13, 30), location="Café Noord",
            url="https://calendar.google.com/e3")
add_meeting("Dentist", "google:personal:you@example.org", at(1, 8, 30), at(1, 9), url="https://calendar.google.com/e1")
add_meeting("Board update", "google:personal:you@example.org", at(2, 17), at(2, 18), writable=False,
            attendees=["email:boss@example.org"], url="https://calendar.google.com/e2")
add_meeting("Orbit pilot kickoff", "notion:work:cal1", at(2, 10), at(2, 11, 30), kind="meeting", project="orbit",
            attendees=["alex", "jonas", "mei"])
add_meeting("Interview: Android role", "notion:work:cal1", at(3, 11), at(3, 12), kind="meeting", project="hiring")
add_meeting("Northwind release", "notion:work:cal1", day(4), day(4), all_day=True, kind="deadline")
add_meeting("Ana's holiday", "notion:work:cal1", day(6), day(9), all_day=True, kind="time_off", project=None)
add_meeting("Climbing", "google:personal:you@example.org", at(-2, 18), at(-2, 20), url="https://calendar.google.com/e4")
add_meeting("Climbing", "google:personal:you@example.org", at(5, 18), at(5, 20), url="https://calendar.google.com/e5")
add_meeting("Moving day", "google:personal:you@example.org", day(11), day(11), all_day=True, url="https://calendar.google.com/e6")
add_meeting("Retro", "notion:work:cal1", at(10, 14), at(10, 15), kind="meeting")
add_meeting("Orbit lab session", "notion:work:cal1", at(16, 9), at(16, 12), kind="meeting", project="orbit")
add_meeting("Quarter planning", "notion:work:cal1", at(23, 10), at(23, 16), kind="meeting", location="Room Atlas")
add_meeting("Northwind 2.5 deadline", "notion:work:cal1", day(30), day(30), all_day=True, kind="deadline")
add_meeting("Allotment open day", "google:personal:you@example.org", at(34, 11), at(34, 15),
            url="https://calendar.google.com/e7")


# Notion entries' page bodies (meetings.body); Google entries have none.
MEETING_BODIES = {
    next(r for r, m in MEETINGS.items() if m["title"] == "Sprint review"):
        "## Agenda\n\n- Demo the new board\n- Release date\n\n## Notes\n\nBring the numbers.\n",
}


def meeting_body(ref):
    md = MEETING_BODIES.get(ref, "")
    return {"ref": ref, "markdown": md, "editable": True,
            "version": hashlib.sha256(md.encode()).hexdigest()[:16]}


def append_under(md, heading, text):
    """Adds `text` at the end of the section under `heading`, as the hub does."""
    lines = md.rstrip("\n").split("\n") if md.strip() else []
    level = lambda l: len(l) - len(l.lstrip("#")) if l.startswith("#") else 0
    key = lambda l: l.lstrip("#").strip().rstrip(":").lower()
    at = next((i for i, l in enumerate(lines) if level(l) and key(l) == heading.lower()), None)
    if at is None:
        return "\n\n".join(x for x in ["\n".join(lines), f"## {heading}", text] if x) + "\n"
    end = next((i for i in range(at + 1, len(lines)) if 0 < level(lines[i]) <= level(lines[at])), len(lines))
    while end > at + 1 and not lines[end - 1].strip():
        end -= 1
    head = lines[:end] + ([""] if end == at + 1 else []) + [text]
    rest = lines[end:]
    return "\n".join(head + ([""] if rest and rest[0].strip() else []) + rest) + "\n"


def meetings_changed(ref):
    m = MEETINGS.get(ref)
    cal = m["calendar"] if m else ref.rsplit(":", 1)[0]
    emit({"type": "meetings.changed", "account": CAL[cal]["account"], "calendar": cal, "meeting": ref})


def list_meetings(q):
    get = lambda k: q.get(k, [None])[0]
    frm = get("from") or day(0)
    to = get("to") or (date.fromisoformat(frm) + timedelta(days=7)).isoformat()
    out = [m for m in MEETINGS.values() if m["start_date"] <= to and m["end_date"] >= frm
           and m.get("project") not in hidden(q)]
    for k in ("account", "project", "kind", "calendar"):
        if get(k):
            out = [m for m in out if m[k] == get(k)]
    if get("text"):
        out = [m for m in out if get("text").lower() in m["title"].lower()]
    out.sort(key=lambda m: (m["start_date"], not m["all_day"], m["start"]))
    limit = int(get("limit") or 100)
    return {"meetings": out[:limit], "truncated": len(out) > limit, "from": frm, "to": to,
            "timezone": "Europe/Berlin"}


def times(req, m=None):
    """start, end, all_day, start_date, end_date from a create/update body."""
    if req.get("date"):
        first = req["date"]
        last = req.get("end_date") or first
        return (f"{first}T00:00:00Z", (date.fromisoformat(last) + timedelta(days=1)).isoformat() + "T00:00:00Z",
                True, first, last)
    if req.get("start"):
        s = instant(req["start"])
        if req.get("end"):
            e = instant(req["end"])
        elif m and not m["all_day"]:
            length = instant(m["end"]) - instant(m["start"])
            e = s + length
        else:
            e = s + timedelta(hours=1)
        su = s.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
        eu = e.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
        return su, eu, False, utc_day(su), utc_day((e - timedelta(seconds=1)).isoformat())
    if req.get("end") and m:
        e = instant(req["end"])
        eu = e.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
        return m["start"], eu, False, m["start_date"], utc_day((e - timedelta(seconds=1)).isoformat())
    return None


KB = {
    "atrium": [("Atrium · Roadmap", "M6", "Today, Inbox/Triage, Projects. Usable on the phone over Tailscale.")],
    "flat": [("Move checklist", "Keys", "Keys handover on the 28th. Movers need the lift booked two days ahead.")],
    "northwind": [
        ("Northwind · Project brief", "Staging", "Staging runs on their infrastructure; API keys come from their IT."),
        ("Sprint 14 notes", "Demo", "Demo recorded, to be shared with the client by the end of the week."),
    ],
    "hiring": [("Android role · Loop", "Interviews", "Four interviews: intro, take-home review, system design, team fit.")],
}


class Hub(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        print(f"{self.command} {self.path} -> {args[1] if len(args) > 1 else ''}", flush=True)

    def send_json(self, body, status=200):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def error(self, status, message):
        self.send_json({"error": message}, status)

    def body(self):
        n = int(self.headers.get("content-length") or 0)
        return json.loads(self.rfile.read(n) or b"{}")

    def authorized(self):
        auth = self.headers.get("authorization", "")
        if not auth.startswith("Bearer ") or auth == "Bearer refuse":
            self.error(401, "unknown or revoked token")
            return False
        return True

    def do_GET(self):
        url = urlparse(self.path)
        q = parse_qs(url.query)
        p = url.path
        if p == "/health":
            return self.send_json({"status": "ok"})
        if not self.authorized():
            return
        if p == "/v1/today":
            tasks = [t for t in TASKS.values() if open_task(t) and ME in t["assignees"] and t["due"]
                     and t["due"] <= day(0) and t["project"] not in ARCHIVED]
            tasks.sort(key=lambda t: t["due"])
            return self.send_json({"date": day(0), "timezone": "Europe/Berlin", "me": ME, "tasks": [listed(t) for t in tasks]})
        if p == "/v1/tasks":
            return self.send_json(list_tasks(q))
        if p == "/v1/tasks/review":
            r = review(q)
            return self.send_json(r) if r else self.error(404, "no such project")
        m = re.fullmatch(r"/v1/tasks/(.+)/body", p)
        if m:
            ref = unquote(m.group(1))
            return self.send_json(body_of(ref)) if ref in TASKS else self.error(404, "no such task")
        m = re.fullmatch(r"/v1/tasks/(.+)", p)
        if m:
            t = by_ref_or_key(unquote(m.group(1)))
            return self.send_json(shown(t)) if t else self.error(404, "no such task")
        m = re.fullmatch(r"/v1/databases/(.+)", p)
        if m:
            d = database(unquote(m.group(1)))
            return self.send_json(d) if d else self.error(404, "no such database")
        if p == "/v1/projects":
            return self.send_json(projects(q.get("include_archived", [""])[0] == "true"))
        if p == "/v1/handoff/machines":
            return self.send_json(machines())
        m = re.fullmatch(r"/v1/handoff/jobs/(\d+)", p)
        if m:
            j = JOBS.get(int(m.group(1)))
            return self.send_json(j) if j else self.error(404, "no such job")
        if p == "/v1/form-options":
            return self.send_json(form_options())
        if p == "/v1/inbox":
            if q.get("state", ["ready"])[0] == "done":
                extra_items()
                return self.send_json([x for x in EXTRA.values() if x["state"] == "done"])
            out = [item_of(s) for s in SUGGESTIONS.values() if s["status"] == "pending"] + extra_items()
            if q.get("hide_snoozed", ["false"])[0] == "true":
                out = [x for x in out if not x.get("snoozed_until") or x["snoozed_until"] < now()]
            out.sort(key=lambda s: s["created_at"], reverse=True)
            return self.send_json(out)
        if p == "/v1/inbox/skipped":
            return self.send_json(SKIPPED)
        if p == "/v1/suggestions":
            status = q.get("status", ["pending"])[0]
            out = [s for s in SUGGESTIONS.values() if s["status"] == status]
            out.sort(key=lambda s: s["created_at"], reverse=True)
            return self.send_json(out)
        m = re.fullmatch(r"/v1/suggestions/([0-9a-f-]+)", p)
        if m:
            s = SUGGESTIONS.get(m.group(1))
            return self.send_json(s) if s else self.error(404, "no such suggestion")
        if p == "/v1/search":
            hits = [
                {"title": t, "url": None, "project": proj, "account": PROJ[proj][2], "heading": h, "snippet": s, "text": s}
                for proj, items in KB.items() if proj == q.get("project", [proj])[0]
                and proj not in hidden(q)
                for (t, h, s) in items
            ]
            return self.send_json({"hits": hits[: int(q.get("limit", ["5"])[0])]})
        if p == "/v1/meetings":
            if self.headers.get("authorization") == "Bearer nocal":
                return self.error(403, "token 'nocal' lacks the scope meetings:read")
            return self.send_json(list_meetings(q))
        m = re.fullmatch(r"/v1/meetings/(.+)/body", p)
        if m:
            ref = unquote(m.group(1))
            if ref not in MEETINGS:
                return self.error(404, "no such calendar entry")
            if ref.startswith("google:"):
                return self.error(400, "only entries in Notion calendars have a page body")
            return self.send_json(meeting_body(ref))
        m = re.fullmatch(r"/v1/meetings/(.+)", p)
        if m:
            mt = MEETINGS.get(unquote(m.group(1)))
            return self.send_json(mt) if mt else self.error(404, "no such calendar entry")
        if p == "/v1/calendar-status":
            if self.headers.get("authorization") == "Bearer nocal":
                return self.error(403, "token 'nocal' lacks the scope meetings:read")
            for c in CALENDARS:
                c["meetings"] = sum(1 for x in MEETINGS.values() if x["calendar"] == c["ref"])
            return self.send_json({"calendars": CALENDARS, "projection": {
                "target": "google:personal:atrium@group.calendar.google.com", "kinds": ["meeting"],
                "accounts": [], "from": day(-7), "to": day(120), "sent": 4, "queued": 0, "failed": 0,
                "last_error": None, "checked_at": now()}, "timezone": "Europe/Berlin"})
        if p == "/v1/sync-status":
            return self.send_json([])
        if p == "/v1/openapi.json":
            return self.send_json({"openapi": "3.1.0", "info": {"title": "fake hub", "version": "0"}, "paths": {}})
        if p == "/v1/events":
            return self.stream()
        self.error(404, f"no route {p}")

    def do_DELETE(self):
        if not self.authorized():
            return
        m = re.fullmatch(r"/v1/tasks/(.+)", urlparse(self.path).path)
        if m and not m.group(1).startswith("review"):
            t = TASKS.get(unquote(m.group(1)))
            if not t:
                return self.error(404, "no such task")
            if not t["writable"]:
                return self.error(409, f"account {t['account']!r} is read-only: the hub never writes to it")
            if "(locked page)" in t["title"]:
                return self.error(409, "Notion refused the change: the page is locked")
            relatives = above(t["ref"]) + KIDS.get(t["ref"], [])
            for k in KIDS.pop(t["ref"], []):
                PARENT.pop(k, None)
            detach(t["ref"])
            del TASKS[t["ref"]]
            for r in relatives:
                task_changed(r)
            emit({"type": "task.changed", "account": t["account"], "database": t["ref"].rsplit(":", 1)[0], "task": t["ref"]})
            return self.send_json({"status": "sent", "outbox_id": len(TASKS) + 400})
        m = re.fullmatch(r"/v1/meetings/(.+)", urlparse(self.path).path)
        mt = MEETINGS.get(unquote(m.group(1))) if m else None
        if not mt:
            return self.error(404, "no such calendar entry")
        if not mt["writable"]:
            return self.error(409, "this entry cannot be changed from Atrium")
        del MEETINGS[mt["ref"]]
        meetings_changed(mt["ref"])
        self.send_json({"status": "sent", "outbox_id": len(MEETINGS) + 300})

    def update_project(self, pid):
        if pid not in PROJ:
            return self.error(404, f"no project {pid!r}; projects.list has the ids")
        archived = self.body().get("archived")
        if archived is None:
            return self.error(400, "nothing to change: give `archived`")
        if archived != (pid in ARCHIVED):
            (ARCHIVED.add if archived else ARCHIVED.discard)(pid)
            emit({"type": "project.changed", "project": pid, "account": PROJ[pid][2]})
        return self.send_json(next(p for p in projects()["projects"] if p["id"] == pid))

    def update_meeting(self, ref):
        mt = MEETINGS.get(ref)
        if not mt:
            return self.error(404, "no such calendar entry")
        if not mt["writable"]:
            return self.error(409, "this entry cannot be changed from Atrium")
        change = self.body()
        t = times(change, mt)
        if t:
            mt["start"], mt["end"], mt["all_day"], mt["start_date"], mt["end_date"] = t
        for k in ("title", "kind", "project", "attendees", "location"):
            if change.get(k) is not None:
                mt[k] = change[k]
        if change.get("clear_project"):
            mt["project"] = None
        if change.get("clear_location"):
            mt["location"] = None
        if change.get("body") is not None or change.get("append_body"):
            if ref.startswith("google:"):
                return self.error(400, "only entries in Notion calendars have a page body")
            md = MEETING_BODIES.get(ref, "")
            if change.get("body") is not None:
                md = change["body"]
            elif change.get("append_under"):
                md = append_under(md, change["append_under"].strip(), change["append_body"].strip())
            else:
                md = (md.rstrip("\n") + "\n\n" if md.strip() else "") + change["append_body"].strip() + "\n"
            MEETING_BODIES[ref] = md
        mt["updated_at"] = now()
        meetings_changed(ref)
        self.send_json({"status": "sent", "meeting": mt, "outbox_id": len(MEETINGS) + 200})

    def do_PATCH(self):
        if not self.authorized():
            return
        m = re.fullmatch(r"/v1/meetings/(.+)", urlparse(self.path).path)
        if m:
            return self.update_meeting(unquote(m.group(1)))
        m = re.fullmatch(r"/v1/projects/(.+)", urlparse(self.path).path)
        if m:
            return self.update_project(unquote(m.group(1)))
        m = re.fullmatch(r"/v1/tasks/(.+)", urlparse(self.path).path)
        t = TASKS.get(unquote(m.group(1))) if m else None
        if not t:
            return self.error(404, "no such task")
        if not t["writable"]:
            return self.error(409, f"account {t['account']!r} is read-only: the hub never writes to it")
        if "(locked page)" in t["title"]:
            return self.error(409, "Notion refused the change: the page is locked")
        change = self.body()
        if change.get("status") and change.get("status_option"):
            return self.error(400, "give status or status_option, not both")
        if change.get("body") is not None and change.get("body_version") not in (None, body_of(t["ref"])["version"]):
            return self.error(409, "the page body changed in Notion since it was read")
        if change.get("body") is not None and not body_of(t["ref"])["editable"]:
            return self.error(409, "this page body cannot be replaced from Atrium")
        bad = self.check_links(t, change)
        if bad:
            return self.error(*bad)
        to = change.get("project")
        if to is not None and to != t["project"]:
            if t["project"] not in MOVABLE:
                return self.error(409, "tasks in this database cannot change project: it has no project property")
            if to not in PROJ or PROJ[to][2] != t["account"]:
                return self.error(409, "a task cannot move between Notion workspaces")
        apply = lambda: self.apply_task(t, change)
        if OPTS.queued:
            outbox = int(time.time() * 1000) % 100000
            threading.Timer(3, lambda: (apply(), emit({"type": "write.finished", "outbox_id": outbox,
                                                        "account": t["account"], "status": "sent",
                                                        "task": t["ref"]}))).start()
            return self.send_json({"status": "queued", "outbox_id": outbox})
        apply()
        self.send_json({"status": "sent", "task": shown(t), "outbox_id": len(TASKS) + 100})

    def check_links(self, t, change):
        """A size, parent, subtasks or blockers change the hub would refuse: (status, message), or None."""
        wants = [k for k in ("size", "parent", "subtasks", "blocked_by") if k in change]
        if not wants:
            return None
        if change.get("blocked_by") is not None:
            if t["project"] not in SIZED:
                return (409, "tasks in this database cannot be blocked by others: its mapping does not map blocked_by and blocking")
            for r in change["blocked_by"]:
                o = by_ref_or_key(r)
                if not o:
                    return (404, f"no task {r}")
                if o["ref"].rsplit(":", 1)[0] != t["ref"].rsplit(":", 1)[0]:
                    return (400, f"{r} is in another database: a task can only be blocked by tasks in its own database")
                # Following o's blockers back must never reach t.
                seen, todo = set(), [o["ref"]]
                while todo:
                    x = todo.pop()
                    if x == t["ref"]:
                        return (400, f"{r} is this task or waits for it: blockers cannot loop")
                    if x not in seen:
                        seen.add(x)
                        todo += BLOCKERS.get(x, [])
            if wants == ["blocked_by"]:
                return None
        if t["project"] not in SIZED:
            return (409, "tasks in this database have no size or subtasks: its mapping does not map them")
        if change.get("size") not in (None, "quick", "session", "feature"):
            return (400, f"unknown size {change['size']!r}")
        db = t["ref"].rsplit(":", 1)[0]
        named = ([change["parent"]] if change.get("parent") else []) + list(change.get("subtasks") or [])
        for r in named:
            o = by_ref_or_key(r)
            if not o:
                return (404, f"no task {r}")
            if o["ref"].rsplit(":", 1)[0] != db:
                return (400, f"{r} is in another database: a subtask stays in its parent's database")
        if change.get("parent"):
            p = by_ref_or_key(change["parent"])["ref"]
            if p == t["ref"] or t["ref"] in above(p):
                return (400, "a task cannot be its own subtask")
        for r in change.get("subtasks") or []:
            o = by_ref_or_key(r)["ref"]
            if o == t["ref"] or o in above(t["ref"]):
                return (400, f"{r} is this task or above it: a task cannot be its own subtask")
        return None

    def apply_task(self, t, change):
        for k in ("title", "status", "priority", "due", "assignees", "project"):
            if change.get(k) is not None:
                t[k] = change[k]
        if change.get("status"):
            t["status_option"] = next((o["name"] for o in statuses(t["project"]) if o["status"] == change["status"]), None)
        if change.get("status_option"):
            o = next((o for o in statuses(t["project"]) if o["name"].lower() == change["status_option"].lower()), None)
            if o:
                t["status_option"], t["status"] = o["name"], o["status"]
        if change.get("clear_due"):
            t["due"] = None
        for k, v in (change.get("properties") or {}).items():
            t["properties"][k] = v
        if change.get("body") is not None:
            BODIES[t["ref"]] = change["body"]
        if change.get("append_body"):
            BODIES[t["ref"]] = (BODIES.get(t["ref"], "").rstrip() + "\n\n" + change["append_body"]).strip()
        ref = t["ref"]
        # Who else changes with it: its old and new parents and the tasks above, its old and new subtasks,
        # its old and new blockers, and the tasks it blocks when it is finished or reopened.
        relatives = set(above(ref)) | set(KIDS.get(ref, [])) | set(BLOCKERS.get(ref, []))
        if change.get("status") or change.get("status_option"):
            relatives |= set(blocking(ref))
        if change.get("blocked_by") is not None:
            BLOCKERS[ref] = list(dict.fromkeys(by_ref_or_key(r)["ref"] for r in change["blocked_by"]))
            relatives |= set(BLOCKERS[ref])
        if "size" in change:
            if change["size"]:
                t["size"] = change["size"]
            else:
                t.pop("size", None)
        if "parent" in change:
            if change["parent"]:
                attach(ref, by_ref_or_key(change["parent"])["ref"])
            else:
                detach(ref)
        if change.get("subtasks") is not None:
            order = [by_ref_or_key(r)["ref"] for r in change["subtasks"]]
            for k in KIDS.get(ref, []):
                if k not in order:
                    relatives.add(k)
                    PARENT.pop(k, None)
            KIDS[ref] = []
            for k in dict.fromkeys(order):
                relatives |= {k, *above(k)}
                attach(k, ref)
        relatives |= set(above(ref)) | set(KIDS.get(ref, []))
        relatives.discard(ref)
        t["updated_at"] = now()
        task_changed(ref)
        for r in relatives:
            if r in TASKS:
                task_changed(r)

    def do_POST(self):
        if not self.authorized():
            return
        p = urlparse(self.path).path
        m = re.fullmatch(r"/v1/tasks/(.+)/handoff/request", p)
        if m:
            ref = unquote(m.group(1))
            t = TASKS.get(ref)
            req = self.body()
            mach = next((x for x in MACHINES if x["id"] == req.get("machine")), None)
            if not t or not mach:
                return self.error(404, "no such task or machine")
            job_id = len(JOBS) + 1
            JOBS[job_id] = {"id": job_id, "task": ref, "machine": mach["id"], "machine_label": mach["label"],
                            "model": req["model"], "mode": req.get("mode", "plan"), "repo": req.get("repo"),
                            "t3_tools": True, "state": "pending", "requested_at": now(), "requested_by": "dev"}
            threading.Thread(target=run_job, args=(job_id,), daemon=True).start()
            return self.send_json(JOBS[job_id])
        m = re.fullmatch(r"/v1/tasks/(.+)/handoff", p)
        if m:
            ref = unquote(m.group(1))
            t = TASKS.get(ref)
            if not t:
                return self.error(404, f"no task {ref}")
            req = self.body()
            if not str(req.get("link", "")).startswith("https://"):
                return self.error(400, "link must be an https:// address")
            t["thread"] = {"thread_id": req["thread_id"], "link": req["link"], "model": req.get("model"),
                           "branch": req.get("branch"), "started_at": now(), "started_by": "dev"}
            task_changed(ref)
            return self.send_json(shown(t))
        m = re.fullmatch(r"/v1/inbox/skipped/(\d+)/promote", p)
        if m:
            x = next((y for y in SKIPPED if y["id"] == int(m.group(1))), None)
            if not x:
                return self.error(404, "no such skipped email")
            sid, sg = suggestion(f"Follow up: {x['subject']}", None,
                                 {"kind": "email", "message_id": x["message_id"], "account": x["account"],
                                  "from": x["from"], "subject": x["subject"]}, [])
            SUGGESTIONS[sid] = sg
            x["promoted"] = sid
            inbox_changed(sid, "ready")
            return self.send_json(item_of(sg))
        m = re.fullmatch(r"/v1/inbox/([0-9a-f-]+)/(accept|dismiss|snooze|handoff|push|process)", p)
        if m:
            iid, verb = m.groups()
            s = SUGGESTIONS.get(iid)
            x = EXTRA.get(iid)
            if x and x["kind"] == "meeting_note" and verb in ("push", "process", "handoff"):
                req, steps, note = self.body(), x["steps"], x["note"]
                if verb == "push":
                    create = req.get("create")
                    if create:
                        t = times(create) or times({"start": note["started_at"], "end": None})
                        start, end, all_day, first, last = t
                        ref = add_meeting(create.get("title") or note["title"], create["calendar"], start, end,
                                          kind=create.get("kind"), project=create.get("project"))
                        meetings_changed(ref)
                        note["meeting"] = ref
                    elif req.get("meeting"):
                        note["meeting"] = req["meeting"]
                    if not note.get("meeting"):
                        return self.error(409, "no Notion entry matches this note: choose one, or add it to Notion")
                    note["meeting_title"] = MEETINGS[note["meeting"]]["title"]
                    note["meeting_url"] = MEETINGS[note["meeting"]]["url"]
                    steps["pushed_at"] = now()
                else:
                    # A processed note, done or not, can be processed again.
                    if steps["processing_since"]:
                        return self.error(409, "an agent is processing the note already")
                    steps["processing_since"] = now()
                    x["state"] = "ready"
                    x["handoff"] = {"comment": req.get("comment", ""), "model": req.get("model"), "by": "anton", "at": now()}

                    def processed(x=x, iid=iid):
                        x["steps"].update(processing_since=None, processed_at=now(), made=2)
                        if x["steps"]["pushed_at"]:
                            x.update(state="done", decided_at=now())
                        inbox_changed(iid, x["state"])

                    threading.Timer(4, processed).start()
                if steps["pushed_at"] and steps["processed_at"] and not steps["processing_since"]:
                    x.update(state="done", decided_at=now())
                inbox_changed(iid, x["state"])
                return self.send_json(x)
            if verb == "snooze":
                until = self.body().get("until")
                (s if s else x or {})["snoozed_until"] = until
                inbox_changed(iid, "ready")
                return self.send_json(item_of(s) if s else x)
            if verb == "dismiss" or verb == "handoff":
                state = "dismissed" if verb == "dismiss" else "processing"
                if s:
                    s["status"] = "dismissed" if verb == "dismiss" else "processing"
                elif x:
                    x["state"] = state
                inbox_changed(iid, state)
                return self.send_json(item_of(s) if s else x)
            if x:
                x["state"] = "done"
                inbox_changed(iid, "done")
                return self.send_json({"item": x, "write": {"status": "sent", "url": None, "error": None}, "outbox_id": None})
            if not s or s["status"] != "pending":
                return self.error(404, "no ready item with that id")
            draft = (self.body().get("action") or s["action"])
            project = draft.get("project") or "atrium"
            if project not in PROJ or not PROJ[project][4]:
                return self.error(409, "that database is read-only")
            add_task(draft["title"], project, draft.get("due"), priority=draft.get("priority") or "medium",
                     assignees=draft.get("assignees") or [])
            s["status"] = "accepted"
            ref = list(TASKS)[-1]
            inbox_changed(iid, "done")
            task_changed(ref)
            return self.send_json({"item": item_of(s), "write": {"status": "sent", "url": TASKS[ref]["url"], "error": None}, "outbox_id": None})
        m = re.fullmatch(r"/v1/suggestions/([0-9a-f-]+)/(accept|dismiss)", p)
        if m:
            s = SUGGESTIONS.get(m.group(1))
            if not s or s["status"] != "pending":
                return self.error(404, "no pending suggestion with that id")
            if m.group(2) == "dismiss":
                s["status"] = "dismissed"
                emit({"type": "suggestion.updated", "id": s["id"], "status": "dismissed", "account": None})
                return self.send_json(s)
            draft = self.body()["draft"]
            project = draft.get("project") or "atrium"
            if project not in PROJ or not PROJ[project][4]:
                return self.error(409, "that database is read-only")
            add_task(draft["title"], project, draft.get("due"), priority=draft.get("priority") or "medium",
                     assignees=draft.get("assignees") or [])
            s["status"] = "accepted"
            ref = list(TASKS)[-1]
            emit({"type": "suggestion.updated", "id": s["id"], "status": "accepted", "account": None})
            task_changed(ref)
            return self.send_json({"status": "sent", "url": TASKS[ref]["url"], "error": None})
        if p == "/v1/tasks":
            req = self.body()
            parent = by_ref_or_key(req.get("parent")) if req.get("parent") else None
            if req.get("parent") and not parent:
                return self.error(404, f"no task {req['parent']}")
            if parent and parent["project"] not in SIZED:
                return self.error(409, "tasks in this database cannot have subtasks")
            # A subtask goes in its parent's database and project.
            project = (parent and parent["project"]) or req.get("project") or next((x[0] for x in PROJECTS if db_ref(x[0]) == req.get("database")), None)
            if project not in PROJ:
                return self.error(404, "no such project or database")
            if not PROJ[project][4]:
                return self.error(409, f"account {PROJ[project][2]!r} is read-only: the hub never writes to it")
            if not (req.get("title") or "").strip():
                return self.error(400, "a task needs a title")
            existing = CREATED.get(req.get("idempotency_key") or "")
            if existing:
                return self.send_json({"status": "sent", "task": listed(TASKS[existing]), "outbox_id": 1})
            ref = add_task(req["title"].strip(), project, req.get("due"), status=req.get("status") or "todo",
                           priority=req.get("priority"), assignees=req.get("assignees") or [],
                           option=req.get("status_option"), size=req.get("size"),
                           parent=parent and parent["ref"])
            if req.get("blocked_by"):
                BLOCKERS[ref] = [by_ref_or_key(r)["ref"] for r in req["blocked_by"] if by_ref_or_key(r)]
            # Created as a blocker: the tasks it blocks wait for it too.
            for r in req.get("blocking") or []:
                other = by_ref_or_key(r)
                if other:
                    BLOCKERS.setdefault(other["ref"], []).append(ref)
                    task_changed(other["ref"])
            if req.get("idempotency_key"):
                CREATED[req["idempotency_key"]] = ref
            if req.get("body"):
                BODIES[ref] = req["body"]
            task_changed(ref)
            for r in above(ref):
                task_changed(r)
            return self.send_json({"status": "sent", "task": listed(TASKS[ref]), "outbox_id": len(TASKS) + 400})
        if p == "/v1/meetings":
            req = self.body()
            cal = CAL.get(req.get("calendar") or "")
            if not cal:
                return self.error(404, "no such calendar")
            t = times(req)
            if not t:
                return self.error(400, "give `start` (and `end`) or `date` (and `end_date`)")
            start, end, all_day, first, last = t
            ref = add_meeting(req["title"], cal["ref"], first if all_day else start, last if all_day else end,
                              all_day=all_day, kind=req.get("kind"), location=req.get("location"),
                              attendees=req.get("attendees") or [], project=req.get("project") or cal["project"])
            meetings_changed(ref)
            return self.send_json({"status": "sent", "meeting": MEETINGS[ref], "outbox_id": len(MEETINGS) + 100})
        if p == "/v1/captures":
            req = self.body()
            text = req["capture"]["selection"]
            low = text.lower()
            project = "northwind" if "northwind" in low else "flat" if re.search(r"flat|mov|bank", low) else "atrium"
            sid, s = suggestion(
                text[:1].upper() + text[1:],
                project,
                {**req["capture"], "kind": "capture"},
                [guess("project", project, 0.7), guess("priority", "medium", 0.5)],
                priority="medium",
                assignees=[ME],
            )
            SUGGESTIONS[sid] = s
            emit({"type": "suggestion.created", "id": sid, "account": None})
            inbox_changed(sid, "ready")
            return self.send_json({"suggestion": s, "guess_error": None})
        self.error(404, f"no route {p}")

    def stream(self):
        q = queue.Queue()
        with LOCK:
            EVENTS.append(q)
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.end_headers()
        try:
            self.wfile.write(b": connected\n\n")
            self.wfile.flush()
            while True:
                try:
                    e = q.get(timeout=15)
                    self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())
                except queue.Empty:
                    self.wfile.write(b": keep-alive\n\n")
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass
        finally:
            with LOCK:
                EVENTS.remove(q)
            self.close_connection = True


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--host", default="0.0.0.0")
    ap.add_argument("--port", type=int, default=7411)
    ap.add_argument("--queued", action="store_true", help="task writes finish a few seconds after they are sent")
    ap.add_argument("--many", type=int, default=0, help="add this many filler tasks to Northwind")
    a = ap.parse_args()
    OPTS.queued, OPTS.many = a.queued, a.many
    for i in range(a.many):
        add_task(f"Filler task {i + 1}", "northwind", None, priority="low", assignees=["mei"], updated=ago(i % 40))
    print(f"fake hub on http://{a.host}:{a.port} (any token but 'refuse')", flush=True)
    ThreadingHTTPServer((a.host, a.port), Hub).serve_forever()


if __name__ == "__main__":
    main()
