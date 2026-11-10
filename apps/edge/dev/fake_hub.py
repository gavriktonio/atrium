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
pairing errors). Tasks whose title contains "read-only" live in the
read-only work account. Nothing here is real data.
"""

import argparse
import json
import queue
import re
import threading
import uuid
from datetime import date, datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlparse

TODAY = date.today()


def day(n):
    return (TODAY + timedelta(days=n)).isoformat()


def now():
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def container(account, db):
    return {"connector": "notion", "account": account, "container_id": db}


PEOPLE = [
    {"id": "alex", "name": "Alex Doe"},
    {"id": "ana", "name": "Ana"},
    {"id": "sam", "name": "Sam"},
    {"id": "priya", "name": "Priya"},
]
ME = "alex"

# id, name, account, database id, writable, people
PROJECTS = [
    ("atrium", "Atrium", "personal", "d1", True, ["alex"]),
    ("flat", "Flat move", "personal", "d2", True, ["alex", "ana"]),
    ("northwind", "Northwind app", "work", "d3", True, ["alex", "sam", "priya"]),
    ("hiring", "Team hiring", "work", "d4", False, ["alex", "priya"]),
]
PROJ = {p[0]: p for p in PROJECTS}


def db_ref(project_id):
    _, _, account, db, _, _ = PROJ[project_id]
    return f"notion:{account}:{db}"


TASKS = {}


def add_task(title, project, due, **kw):
    n = len(TASKS) + 1
    _, _, account, _, writable, _ = PROJ[project]
    ref = f"{db_ref(project)}:t{n}"
    TASKS[ref] = {
        "ref": ref,
        "title": title,
        "status": kw.get("status", "todo"),
        "priority": kw.get("priority", "medium"),
        "due": due,
        "project": project,
        "assignees": kw.get("assignees", [ME]),
        "account": account,
        "writable": writable,
        "url": f"https://www.notion.so/example-{n}",
        "updated_at": now(),
    }


add_task("Send Northwind the sprint demo recording", "northwind", day(-3), priority="high")
add_task("Book movers for the 28th", "flat", day(-1), priority="urgent", assignees=["alex", "ana"])
add_task("Review Sam's onboarding PR", "northwind", day(0), status="in_progress")
add_task("Write ADR 0013: the Atrium app", "atrium", day(0), status="in_progress", priority="high")
add_task("Call the bank about the deposit", "flat", day(0))
add_task("Prepare the interview loop for the Android role", "hiring", day(0), assignees=["alex", "priya"])
add_task("Try the Android build on the emulator", "atrium", day(2))
add_task("Draft the Q1 roadmap for Northwind", "northwind", day(4), priority="high", assignees=["alex", "sam"])
add_task("Order shelves for the hallway", "flat", day(6), priority="low", assignees=["ana"])
add_task("Staging API keys from Northwind IT", "northwind", None, status="blocked", priority="high", assignees=["sam"])
add_task("Set up Tailscale on the phone", "atrium", None, priority="low")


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
            "Update the roadmap after ADR 0013 merges",
            "atrium",
            {"kind": "agent", "client": "claude-code"},
            [],
            priority="low",
            assignees=["alex"],
        ),
    ]
)

EVENTS = []  # one queue per open event stream
LOCK = threading.Lock()


def emit(event):
    with LOCK:
        for q in EVENTS:
            q.put(event)


def task_changed(ref):
    t = TASKS[ref]
    emit({"type": "task.changed", "account": t["account"], "database": ref.rsplit(":", 1)[0], "task": ref})


def form_options():
    return {
        "projects": [
            {"id": p[0], "name": p[1], "targets": [container(p[2], p[3])], "people": p[5]}
            for p in PROJECTS if p[4]
        ],
        "targets": [{"target": container(p[2], p[3]), "name": "Tasks", "project": p[1]} for p in PROJECTS if p[4]],
        "people": PEOPLE,
        "me": ME,
        "refreshed_at": now(),
    }


def projects():
    return {
        "projects": [
            {"id": p[0], "name": p[1], "account": p[2], "databases": [db_ref(p[0])], "people": p[5]}
            for p in PROJECTS
        ],
        "databases": [
            {"ref": db_ref(p[0]), "name": f"{p[1]} · Tasks", "account": p[2], "project": p[0],
             "writable": p[4], "people": p[5]}
            for p in PROJECTS
        ],
        "people": PEOPLE,
        "me": ME,
    }


def open_task(t):
    return t["status"] not in ("done", "cancelled")


def list_tasks(q):
    get = lambda k: q.get(k, [None])[0]
    out = [t for t in TASKS.values() if get("include_done") == "true" or open_task(t)]
    if get("project"):
        out = [t for t in out if t["project"] == get("project")]
    if get("assignee"):
        who = ME if get("assignee") == "me" else get("assignee")
        out = [t for t in out if who in t["assignees"]]
    if get("due_on_or_after"):
        out = [t for t in out if t["due"] and t["due"] >= get("due_on_or_after")]
    if get("due_on_or_before"):
        out = [t for t in out if t["due"] and t["due"] <= get("due_on_or_before")]
    if get("text"):
        out = [t for t in out if get("text").lower() in t["title"].lower()]
    out.sort(key=lambda t: (t["due"] is None, t["due"] or ""))
    limit = int(get("limit") or 50)
    return {"tasks": out[:limit], "truncated": len(out) > limit}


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
            tasks = [t for t in TASKS.values() if open_task(t) and ME in t["assignees"] and t["due"] and t["due"] <= day(0)]
            tasks.sort(key=lambda t: t["due"])
            return self.send_json({"date": day(0), "timezone": "Europe/Berlin", "me": ME, "tasks": tasks})
        if p == "/v1/tasks":
            return self.send_json(list_tasks(q))
        m = re.fullmatch(r"/v1/tasks/(.+)", p)
        if m:
            t = TASKS.get(unquote(m.group(1)))
            return self.send_json(t) if t else self.error(404, "no such task")
        if p == "/v1/projects":
            return self.send_json(projects())
        if p == "/v1/form-options":
            return self.send_json(form_options())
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
                for (t, h, s) in items
            ]
            return self.send_json({"hits": hits[: int(q.get("limit", ["5"])[0])]})
        if p == "/v1/sync-status":
            return self.send_json([])
        if p == "/v1/openapi.json":
            return self.send_json({"openapi": "3.1.0", "info": {"title": "fake hub", "version": "0"}, "paths": {}})
        if p == "/v1/events":
            return self.stream()
        self.error(404, f"no route {p}")

    def do_PATCH(self):
        if not self.authorized():
            return
        m = re.fullmatch(r"/v1/tasks/(.+)", urlparse(self.path).path)
        t = TASKS.get(unquote(m.group(1))) if m else None
        if not t:
            return self.error(404, "no such task")
        if not t["writable"]:
            return self.error(409, f"account {t['account']!r} is read-only: the hub never writes to it")
        change = self.body()
        for k in ("title", "status", "priority", "due", "assignees"):
            if change.get(k) is not None:
                t[k] = change[k]
        if change.get("clear_due"):
            t["due"] = None
        t["updated_at"] = now()
        task_changed(t["ref"])
        self.send_json({"status": "sent", "task": t, "outbox_id": len(TASKS) + 100})

    def do_POST(self):
        if not self.authorized():
            return
        p = urlparse(self.path).path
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
    a = ap.parse_args()
    print(f"fake hub on http://{a.host}:{a.port} (any token but 'refuse')", flush=True)
    ThreadingHTTPServer((a.host, a.port), Hub).serve_forever()


if __name__ == "__main__":
    main()
