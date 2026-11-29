// @ts-check
// The dashboard (ADR 0013, redesigned in ADR 0018): Today, Inbox, Tasks,
// Calendar, Review, project pages and Settings, with a task, calendar
// entry or suggestion pane. Three widths: a full sidebar, an icon rail, and
// the phone with tabs. Every action says what it did and offers Undo,
// which is the inverse write (or, where the hub has none, the write held
// back until the message goes).
//
// Data flows one way: commands answer with cached views, Rust fetches and
// emits `views:changed`, and we read the changed views with `peek`. Writes
// go through Rust too, which applies them to the views at once.

import { html, render, useEffect, useLayoutEffect, useMemo, useRef, useState } from "../vendor/preact-htm.js";
import { api, events, message } from "./bridge.js";
import { Calendar, MeetingPane, NewMeeting, weekOf } from "./calendar.js";
import { addDays, isOpen, isoDate, short, today as localToday } from "./format.js";
import { Handoff } from "./handoff.js";
import { Inbox, isSnoozed, ItemPane, Reason, shown, timeWords } from "./inbox.js";
import { Menu } from "./menu.js";
import { focusLabel, idsOf, makeModel, mergeTasks, projectsOf } from "./model.js";
import { NewTask } from "./newtask.js";
import { Palette } from "./palette.js";
import { freedBy } from "./blockers.js";
import { Empty, HELD, ICON, stepOf, TOUCH } from "./parts.js";
import { Pull } from "./pull.js";
import { Project, Projects } from "./project.js";
import { Review } from "./review.js";
import { Settings, statusLine } from "./settings.js";
import { Fab, Sidebar, TabBar, TopBar } from "./shell.js";
import { TaskPane } from "./task.js";
import { newList, Tasks } from "./tasks.js";
import { Today } from "./today.js";

/**
 * @typedef {import("../types/views").View} View
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").AppInfo} AppInfo
 * @typedef {import("../types/views").FormOptions} FormOptions
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").InboxItem} InboxItem
 * @typedef {import("../types/views").InboxAction} InboxAction
 * @typedef {import("../types/views").FeedbackRequest} FeedbackRequest
 * @typedef {import("../types/views").TodayView} TodayView
 * @typedef {import("../types/views").InboxView} InboxView
 * @typedef {import("../types/views").ProjectsView} ProjectsView
 * @typedef {import("../types/views").ProjectView} ProjectView
 * @typedef {import("../types/views").CalendarView} CalendarView
 * @typedef {import("../types/views").TasksView} TasksView
 * @typedef {import("../types/views").ReviewView} ReviewView
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {import("../types/views").CreateMeetingRequest} CreateMeetingRequest
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").Screen} Screen
 * @typedef {import("./parts.js").Selected} Selected
 * @typedef {import("./parts.js").MenuReq} MenuReq
 * @typedef {import("./parts.js").ListState} ListState
 * @typedef {import("./parts.js").Kept} Kept
 * @typedef {import("./model.js").Scope} Scope
 * @typedef {import("./newtask.js").Preset} Preset
 * @typedef {import("./calendar.js").CalState} CalState
 * @typedef {{ msg: string, undo: () => void, write?: string, created?: string }} UndoEntry
 * @typedef {{ label: string, run: () => void }} ToastAction
 * @typedef {{ msg: string, entry?: UndoEntry, open?: string, action?: ToastAction, bad?: boolean, at: number, ms: number, paused?: number }} Toast
 */

/** How long a message with Undo stays, and how long a held write waits. */
const UNDO_MS = 7000;
const NOTE_MS = 2600;
const SCREENS = /** @type {Screen[]} */ (["today", "inbox", "tasks", "calendar", "review", "project", "projects", "settings"]);

/** @template {import("../types/views").ViewData} T @param {View|undefined} v @returns {T|null} */
const dataOf = (v) => /** @type {T|null} */ (v?.data ?? null);

/** The window's width tier, and the Today stacking, from the window only. */
function useWidth() {
  const [w, setW] = useState(innerWidth);
  useEffect(() => {
    const f = () => setW(innerWidth);
    addEventListener("resize", f);
    return () => removeEventListener("resize", f);
  }, []);
  return w;
}

/** @type {Prefs} */
const EMPTY_PREFS = { projects: {}, groups: [], ui: {}, kept: "device" };

/** The inverse of a task change, from the task as it was; null when the hub cannot express it. @param {TaskItem} t @param {UpdateTaskRequest} c @returns {UpdateTaskRequest|null} */
function inverseOf(t, c) {
  /** @type {UpdateTaskRequest} */
  const inv = {};
  if (c.title !== undefined) inv.title = t.title;
  if (c.status !== undefined || c.status_option !== undefined) {
    if (t.status_option) inv.status_option = t.status_option;
    else inv.status = t.status ?? "todo";
  }
  if (c.priority !== undefined) {
    if (!t.priority) return null;
    inv.priority = t.priority;
  }
  if (c.due !== undefined || c.clear_due) {
    if (t.due) inv.due = t.due;
    else inv.clear_due = true;
  }
  if (c.assignees !== undefined) inv.assignees = t.assignees ?? [];
  if (c.project !== undefined) {
    // A project cannot be cleared, so a task without one has no way back.
    if (!t.project) return null;
    inv.project = t.project;
  }
  if (c.size !== undefined) inv.size = t.size ?? null;
  // Back to its old parent, at the end of its subtasks.
  if (c.parent !== undefined) inv.parent = t.parent?.ref ?? null;
  if (c.subtasks !== undefined) inv.subtasks = (t.subtasks ?? []).map((l) => l.ref);
  if (c.properties) {
    inv.properties = {};
    for (const k of Object.keys(c.properties)) inv.properties[k] = t.properties?.[k] ?? null;
  }
  if (c.body !== undefined || c.append_body !== undefined) return null;
  return inv;
}

function App() {
  const width = useWidth();
  const tier = width < 700 ? "narrow" : width < 1100 ? "mid" : "wide";
  const sw = tier === "wide" ? 236 : 58;
  const stack = tier === "narrow" || width - sw < 760;

  const [views, setViews] = useState(/** @type {Record<string, View>} */ ({}));
  const [conn, setConn] = useState(/** @type {Connection} */ ({ configured: true, live: false, queued: 0 }));
  const [info, setInfo] = useState(/** @type {AppInfo|null} */ (null));
  const [options, setOptions] = useState(/** @type {FormOptions|null} */ (null));
  const [prefs, setPrefs] = useState(EMPTY_PREFS);
  const [route, setRoute] = useState(/** @type {{ screen: Screen, project: string|null }} */ ({ screen: "today", project: null }));
  const [settingsTab, setSettingsTab] = useState("projects");
  const [sel, setSel] = useState(/** @type {Selected|null} */ (null));
  const [lists, setLists] = useState(/** @type {Record<string, ListState>} */ ({ tasks: newList(), project: newList({ scope: "all" }) }));
  const [scopes, setScopes] = useState(/** @type {{ review: Scope }} */ ({ review: "all" }));
  const [collapsed, setCollapsed] = useState(/** @type {Set<string>} */ (new Set()));
  // Parent tasks whose subtasks show under them in the lists; folded by default.
  const [unfolded, setUnfolded] = useState(/** @type {Set<string>} */ (new Set()));
  const [expanded, setExpanded] = useState(/** @type {Set<string>} */ (new Set()));
  const [cal, setCalState] = useState(/** @type {CalState} */ ({ mode: "week", week: localToday(), day: localToday() }));
  const [menu, setMenu] = useState(/** @type {MenuReq|null} */ (null));
  const [palette, setPalette] = useState(false);
  const [newTask, setNewTask] = useState(/** @type {Preset|null} */ (null));
  const [newMeeting, setNewMeeting] = useState(/** @type {{ day?: string, note?: InboxItem }|null} */ (null));
  // The task the Hand off popup is open for, or `item:<id>` for an inbox item.
  const [handoff, setHandoff] = useState(/** @type {string|null} */ (null));
  // The dismissed email item the Give a reason popup is open for (ADR 0034).
  const [reason, setReason] = useState(/** @type {InboxItem|null} */ (null));
  // Hand-offs asked of another machine, by job: their task's title.
  const handoffJobs = useRef(/** @type {Map<number, string>} */ (new Map()));
  const [toast, setToast] = useState(/** @type {Toast|null} */ (null));
  const [note, setNote] = useState(/** @type {{ msg: string, bad?: boolean }|null} */ (null));
  const [drafts, setDrafts] = useState(/** @type {Map<string, InboxAction>} */ (new Map()));
  const [edited, setEdited] = useState(/** @type {Map<string, Set<string>>} */ (new Map()));
  // Where each meeting note goes, when chosen: a Notion entry's ref, or "new".
  const [noteTo, setNoteTo] = useState(/** @type {Map<string, string>} */ (new Map()));
  const [fresh, setFresh] = useState(/** @type {{ id: string, ref?: string }[]} */ ([]));
  // The task being dragged, so the sidebar greys the projects it cannot go to.
  const [drag, setDrag] = useState(/** @type {string|null} */ (null));
  const [, bump] = useState(0);

  // What the event listeners need to see without re-subscribing.
  const loaded = useRef(/** @type {Set<string>} */ (new Set()));
  const history = useRef(/** @type {UndoEntry[]} */ ([]));
  const byWrite = useRef(/** @type {Map<string, UndoEntry>} */ (new Map()));
  const kept = useRef(/** @type {Map<string, Kept>} */ (new Map()));
  // When something was last selected or a menu closed: the click that did it does not close the pane.
  const quiet = useRef(0);
  // Review flags cleared with "Still relevant", for this session.
  const relevant = useRef(/** @type {Set<string>} */ (new Set())).current;
  const live = useRef({ toast, prefs, sel, route, menu, palette, newTask, newMeeting, handoff, reason });
  live.current = { toast, prefs, sel, route, menu, palette, newTask, newMeeting, handoff, reason };

  const put = (/** @type {View} */ v) => setViews((prev) => ({ ...prev, [v.key]: v }));
  /** @param {string} name */
  const load = (name) => {
    if (loaded.current.has(name)) return;
    loaded.current.add(name);
    api.view(name).then(put, (e) => say(message(e), true));
  };

  // ---- Messages and Undo ----

  /** A message. One with Undo stays seven seconds; a plain one never replaces it. @param {string} msg @param {boolean} [bad] */
  const say = (msg, bad = false) => {
    const t = live.current.toast;
    if (t?.entry && Date.now() - t.at < t.ms) setNote({ msg, bad });
    else setToast({ msg, bad, at: Date.now(), ms: bad ? 6000 : NOTE_MS });
  };
  /**
   * An action's message, with Undo when `undo` is given (and ⌘Z behind it).
   * @param {string} msg @param {(() => void)|null} undo @param {{ open?: string, write?: string, action?: ToastAction }} [o]
   * @returns {UndoEntry|null}
   */
  const act = (msg, undo, o = {}) => {
    if (!undo) {
      if (o.action) setToast({ msg, action: o.action, at: Date.now(), ms: UNDO_MS });
      else say(msg);
      return null;
    }
    /** @type {UndoEntry} */
    const entry = { msg, undo, write: o.write };
    history.current.push(entry);
    if (history.current.length > 30) history.current.shift();
    if (o.write) byWrite.current.set(o.write, entry);
    setToast({ msg, entry, open: o.open, action: o.action, at: Date.now(), ms: UNDO_MS });
    return entry;
  };
  /** @param {UndoEntry|undefined} u */
  const undoEntry = (u) => {
    if (!u) {
      setToast({ msg: "Nothing to undo", at: Date.now(), ms: NOTE_MS });
      return;
    }
    const i = history.current.indexOf(u);
    if (i >= 0) history.current.splice(i, 1);
    setToast({ msg: `Undone: ${u.msg}`, at: Date.now(), ms: 3000 });
    u.undo();
  };
  useEffect(() => {
    if (!toast || toast.paused) return;
    const t = setTimeout(() => setToast(null), Math.max(1500, toast.ms - (Date.now() - toast.at)));
    return () => clearTimeout(t);
  }, [toast]);
  useEffect(() => {
    if (!note) return;
    const t = setTimeout(() => setNote(null), note.bad ? 6000 : NOTE_MS);
    return () => clearTimeout(t);
  }, [note]);

  // ---- Start: app info, connection, preferences, the main views, live events ----
  /** A screen the menu bar asks for, as `screen/tab` (Settings… opens `settings/capture`), or `task/<ref>` (the Today widget). @param {string} r */
  const routeTo = (r) => {
    const [screen, tab] = r.split("/");
    if (screen === "task" && tab) {
      setRoute({ screen: "today", project: null });
      setSel({ kind: "task", ref: decodeURIComponent(tab) });
      return;
    }
    if (!SCREENS.includes(/** @type {Screen} */ (screen))) return;
    setRoute({ screen: /** @type {Screen} */ (screen), project: null });
    setSel(null);
    if (screen === "settings" && tab) setSettingsTab(tab);
  };
  useEffect(() => {
    const asked = location.hash.slice(1);
    if (asked) {
      routeTo(asked);
      window.history.replaceState(window.history.state, "", location.pathname);
    } else {
      // A link that started the app (the Android widget's) can come before this page listens.
      api.takeRoute().then((r) => r && routeTo(r));
    }
    api.info().then(setInfo);
    api.connection().then((c) => {
      setConn(c);
      if (!c.configured) {
        setRoute({ screen: "settings", project: null });
        setSettingsTab("connection");
      }
    });
    api.prefs().then((p) => {
      setPrefs(p);
      const opens = /** @type {Screen|undefined} */ (p.ui.opens);
      if (opens && SCREENS.includes(opens) && !asked) setRoute((r) => (r.screen === "today" ? { ...r, screen: opens } : r));
    }, () => {});
    api.formOptions().then(setOptions);
    for (const v of ["today", "tasks", "inbox", "projects", "calendar", "review"]) load(v);
    const subs = [
      events.viewsChanged((names) => {
        for (const n of names) if (loaded.current.has(n)) api.peek(n).then(put);
      }),
      events.connectionChanged((c) => {
        setConn((old) => {
          if (c.configured && (!old.configured || old.hub_url !== c.hub_url)) api.formOptions().then(setOptions);
          return c;
        });
      }),
      events.handoffChanged((c) => {
        const title = handoffJobs.current.get(c.job);
        if (title == null || (c.state !== "started" && c.state !== "failed")) return;
        handoffJobs.current.delete(c.job);
        api.handoffJob(c.job).then(
          (j) => j.state === "started"
            ? say(`Started on ${j.machine_label}${j.thread?.branch ? ` on ${j.thread.branch}` : ""}: ${short(title, 30)}${j.warning ? `, but ${j.warning}` : ""}`, !!j.warning)
            : say(`${j.machine_label} could not start it: ${j.error ?? "unknown error"}`, true),
          (e) => say(message(e), true),
        );
      }),
      events.writeSettled((s) => {
        const entry = byWrite.current.get(s.id);
        byWrite.current.delete(s.id);
        if (s.created) {
          if (entry) entry.created = s.created;
          setFresh((f) => f.map((x) => (x.id === s.id ? { ...x, ref: s.created ?? undefined } : x)));
        }
        if (!s.ok) {
          // Nothing to take back: the change was refused and is reverted.
          if (kept.current.delete(s.target)) bump((n) => n + 1);
          if (entry) history.current = history.current.filter((e) => e !== entry);
          setToast((t) => (t?.entry && t.entry === entry ? null : t));
          setNote({ msg: `Not saved: ${s.error ?? "the hub refused the change"}`, bad: true });
          if (s.target.startsWith("new:")) setFresh((f) => f.filter((x) => x.id !== s.id));
        }
      }),
      events.pairFailed((e) => say(`Pairing failed: ${e}`, true)),
      events.prefsChanged((p) => setPrefs(p)),
      events.route(routeTo),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, []);

  // The theme: System, or pinned light or dark.
  useEffect(() => {
    const t = prefs.ui.theme;
    if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
    else delete document.documentElement.dataset.theme;
  }, [prefs.ui.theme]);

  // ---- The data every screen derives from ----
  const todayData = /** @type {TodayView|null} */ (dataOf(views.today));
  const tasksData = /** @type {TasksView|null} */ (dataOf(views.tasks));
  const inboxData = /** @type {InboxView|null} */ (dataOf(views.inbox));
  // Ready items, and the done meeting notes that can be processed again.
  const inboxItems = [...(inboxData?.items ?? []), ...(inboxData?.done ?? [])];
  const projectsData = /** @type {ProjectsView|null} */ (dataOf(views.projects));
  const calendarData = /** @type {CalendarView|null} */ (dataOf(views.calendar));
  const reviewData = /** @type {ReviewView|null} */ (dataOf(views.review));
  const projectData = route.project ? /** @type {ProjectView|null} */ (dataOf(views[`project:${route.project}`])) : null;
  const today = todayData?.date ?? localToday();
  const marks = Object.values(views)[0]?.pending ?? [];
  const ui = prefs.ui;
  for (const [ref, k] of kept.current) if (k.day !== today) kept.current.delete(ref);

  const people = useMemo(() => {
    const m = new Map();
    for (const p of options?.people ?? []) m.set(p.id, p.name);
    for (const p of projectsData?.people ?? []) m.set(p.id, p.name);
    return m;
  }, [options, projectsData]);
  const me = projectsData?.me ?? todayData?.me ?? options?.me ?? null;
  const focus = useMemo(() => new Set(/** @type {string[]} */ (ui.focus ?? [])), [ui.focus]);
  // Shared with the Today widget, as the project filter is.
  const todayScope = /** @type {Scope} */ (["mine", "others", "all"].includes(/** @type {string} */ (ui.todayScope)) ? ui.todayScope : "mine");
  const projectViews = Object.entries(views).filter(([k]) => k.startsWith("project:")).map(([, v]) => /** @type {ProjectView|null} */ (dataOf(v))?.tasks);
  const allTasks = mergeTasks([
    [...kept.current.values()].map((k) => k.task),
    reviewData?.done,
    reviewData?.flagged,
    ...projectViews,
    todayData?.tasks,
    tasksData?.tasks,
  ]);
  const flags = useMemo(() => {
    /** @type {Map<string, import("../types/views").TaskWarning[]>} */
    const out = new Map();
    // Overdue tasks are on Today; Review lists the rest.
    for (const f of reviewData?.flagged ?? []) {
      const w = f.warnings.filter((x) => x !== "overdue");
      if (w.length) out.set(f.ref, w);
    }
    return out;
  }, [reviewData]);
  const projects = useMemo(() => projectsOf(projectsData?.projects ?? [], projectsData?.databases ?? [], prefs), [projectsData, prefs]);
  const m = makeModel({ projects, groups: prefs.groups, me, today, tasks: allTasks, focus, mineRule: ui.mineRule !== false, people, flags, databases: projectsData?.databases ?? [] });

  // Calendar months for the Calendar screen.
  const weekStart = weekOf(/** @type {any} */ ({ ui }), cal.week);
  const months = useMemo(() => {
    const span = cal.mode === "week" ? [weekStart, addDays(weekStart, 6)] : cal.mode === "month" ? [addDays(weekStart, 3), addDays(weekStart, 3)] : [weekStart, addDays(weekStart, 21)];
    const out = new Set([span[0].slice(0, 7), span[1].slice(0, 7)]);
    return [...out];
  }, [cal.mode, weekStart]);
  useEffect(() => {
    if (route.screen === "calendar" || route.screen === "project") for (const mo of months) load(`month:${mo}`);
  }, [route.screen, months.join()]);
  // The months of the Inbox's meeting notes, for the entries each can go to.
  const noteMonths = [...new Set((inboxData?.items ?? []).flatMap((x) => (x.note?.started_at ? [isoDate(new Date(x.note.started_at)).slice(0, 7)] : [])))].join();
  useEffect(() => {
    if (route.screen === "inbox") for (const mo of noteMonths.split(",").filter(Boolean)) load(`month:${mo}`);
  }, [route.screen, noteMonths]);
  const monthViews = months.map((mo) => /** @type {CalendarView|null} */ (dataOf(views[`month:${mo}`])));
  /** @param {(MeetingItem[]|undefined)[]} lists */
  const mergeMeetings = (lists) => {
    const out = new Map();
    for (const l of lists) for (const x of l ?? []) out.set(x.ref, x);
    return [...out.values()];
  };
  const calMeetings = mergeMeetings(monthViews.map((v) => v?.meetings));
  const allMeetings = mergeMeetings([
    todayData?.meetings,
    calendarData?.meetings,
    ...Object.entries(views).filter(([k]) => k.startsWith("month:")).map(([, v]) => /** @type {CalendarView|null} */ (dataOf(v))?.meetings),
  ]);

  // ---- Navigation ----
  const narrow = tier === "narrow";
  // Phones: each pushed screen, pane and overlay (menu, sheet, search) is a
  // history entry, so the back button closes the topmost and restores the
  // one below. `ov` is how many overlays the current entry was pushed for,
  // `pane` the depth of the open pane's first entry, and `next` what the
  // coming popstate is: one of ours to ignore, or a pane closing.
  const nav = useRef({ ov: 0, pane: 0, next: /** @type {""|"skip"|"restore"} */ ("") });
  const depthNow = () => window.history.state?.depth ?? 0;
  /** @param {object} state */
  const push = (state) => {
    if (narrow) window.history.pushState({ ...state, depth: depthNow() + 1 }, "");
  };
  const nOv = narrow ? [menu, palette, newTask, newMeeting, handoff].filter(Boolean).length : 0;
  useEffect(() => {
    const n = nav.current;
    if (nOv > n.ov) {
      for (let i = n.ov + 1; i <= nOv; i++) window.history.pushState({ ...window.history.state, depth: depthNow() + 1, ov: i }, "");
    } else if (nOv < n.ov) {
      // Closed on screen: drop its entries without acting on the popstate.
      n.next = "skip";
      window.history.go(nOv - n.ov);
    }
    n.ov = nOv;
  }, [nOv]);
  useEffect(() => {
    const pop = (/** @type {PopStateEvent} */ e) => {
      const s = e.state ?? {};
      const n = nav.current;
      const why = n.next;
      n.next = "";
      n.ov = s.ov ?? 0;
      if (why === "skip") return;
      const L = live.current;
      /** @type {[unknown, () => void][]} */
      const open = /** @type {[unknown, () => void][]} */ ([
        [L.newTask, () => setNewTask(null)],
        [L.newMeeting, () => setNewMeeting(null)],
        [L.handoff, () => setHandoff(null)],
        [L.reason, () => setReason(null)],
        [L.palette, () => setPalette(false)],
        [L.menu, () => setMenu(null)],
      ]).filter(([v]) => v);
      // The back button closes the topmost overlay first.
      if (why !== "restore" && open.length > n.ov) {
        for (const [, close] of open.slice(n.ov)) close();
        return;
      }
      for (const [, close] of open) close();
      if (!s.sel) n.pane = 0;
      setSel(s.sel ?? null);
      setRoute({ screen: s.screen ?? live.current.route.screen, project: s.project ?? null });
    };
    addEventListener("popstate", pop);
    return () => removeEventListener("popstate", pop);
  }, []);
  /** @param {Screen} screen */
  const go = (screen) => {
    if (screen === live.current.route.screen && screen !== "project") {
      setSel(null);
      return;
    }
    const depth = narrow ? depthNow() : 0;
    if (depth) {
      nav.current = { ov: 0, pane: 0, next: "skip" };
      window.history.go(-depth);
    }
    setRoute({ screen, project: null });
    setSel(null);
    setMenu(null);
    setFresh([]);
    if (screen === "review") load("review");
  };
  /**
   * Opens a pane, or closes it with null. On the phone each pane opened
   * from another is its own entry, so the back button walks back through
   * them; `replace` swaps the open one instead (the next suggestion).
   * `keep` keeps the desktop's trail of tasks to go back to.
   * @param {Selected|null} s @param {boolean} [replace] @param {boolean} [keep]
   */
  const select = (s, replace = false, keep = false) => {
    quiet.current = Date.now();
    if (!keep) setTrail([]);
    const cur = live.current.sel;
    if (narrow) {
      const n = nav.current;
      if (s && cur && replace) window.history.replaceState({ ...window.history.state, sel: s }, "");
      else if (s && JSON.stringify(s) !== JSON.stringify(cur)) {
        push({ ...live.current.route, sel: s });
        if (!cur) n.pane = depthNow();
      } else if (!s && cur && n.pane > 0 && n.pane <= depthNow()) {
        // Back to the entry under the first pane, past any overlays on top.
        window.history.go(n.pane - 1 - depthNow());
        nav.current = { ov: 0, pane: 0, next: "restore" };
        return;
      }
    }
    setSel(s);
  };
  const closePane = () => select(null);
  // The desktop's trail of tasks opened from a pane's links (a blocker, the
  // parent, a subtask), for its back button and ⌘[. The phone's back button
  // already walks back through panes.
  const [trail, setTrail] = useState(/** @type {string[]} */ ([]));
  /** Opens a task a pane links to, remembering the open one. @param {string} ref */
  const follow = (ref) => {
    const cur = live.current.sel;
    if (cur?.kind === "task" && cur.ref !== ref && !narrow) setTrail((tr) => [...tr.filter((r) => r !== cur.ref).slice(-19), cur.ref]);
    select({ kind: "task", ref }, false, true);
  };
  const back = () => {
    const prev = trail[trail.length - 1];
    if (!prev) return;
    setTrail((tr) => tr.slice(0, -1));
    select({ kind: "task", ref: prev }, false, true);
  };

  // ---- Preferences ----
  /** @param {Prefs} next @param {string} [msg] @param {boolean} [undo] */
  const savePrefs = (next, msg, undo = true) => {
    const before = live.current.prefs;
    setPrefs(next);
    api.savePrefs(next).then(setPrefs, (e) => {
      setPrefs(before);
      say(`Not saved: ${message(e)}`, true);
    });
    if (msg) {
      act(msg, undo ? () => {
        setPrefs(before);
        api.savePrefs(before).then(setPrefs);
      } : null);
    }
  };
  /** @param {string} key @param {unknown} value */
  const setUi = (key, value) => {
    const p = live.current.prefs;
    savePrefs({ ...p, ui: { ...p.ui, [key]: value } });
  };

  // ---- The project filter ----
  /** @param {Set<string>} next */
  const focusTo = (next) => setUi("focus", [...next]);
  /** @param {"all"|"account"|"group"|"project"} kind @param {string} [id] @param {boolean} [only] */
  const setFocus = (kind, id = "", only = false) => {
    const prev = new Set(focus);
    const everyId = m.live.map((p) => p.id);
    const ids = kind === "all" ? [] : idsOf(m.tree, kind, id);
    /** @type {Set<string>} */
    let next;
    if (kind === "all") next = new Set();
    // "Only" on what is already the whole filter takes the filter away.
    else if (only) next = ids.length === prev.size && ids.every((i) => prev.has(i)) ? new Set() : new Set(ids);
    else {
      // No filter means all are shown, so the first untick takes one away from all of them.
      next = new Set(prev.size ? prev : everyId);
      if (ids.every((i) => next.has(i))) ids.forEach((i) => next.delete(i));
      else ids.forEach((i) => next.add(i));
      if (!next.size) {
        say("One project at least stays ticked. “All projects” ticks every one.");
        return;
      }
    }
    if (next.size === everyId.length) next = new Set();
    if (next.size === prev.size && [...next].every((x) => prev.has(x))) return;
    focusTo(next);
    act(`Showing ${next.size ? focusLabel(m.tree, next) : "all projects"}`, () => focusTo(prev));
  };
  /** After the filter, an archive or a calendar switch: leave a page or a pane no longer covered. */
  useEffect(() => {
    if (route.screen === "project" && route.project && !m.inFocus(route.project)) setRoute({ screen: "tasks", project: null });
    if (sel?.kind === "task") {
      const t = m.task(sel.ref);
      if (t && !m.inFocus(t.project, t.account)) setSel(null);
    }
    if (sel?.kind === "meeting") {
      const x = allMeetings.find((x) => x.ref === sel.ref);
      if (x && (!m.meetingShown(x) || (/** @type {string[]} */ (ui.calOff ?? [])).includes(x.calendar))) setSel(null);
    }
  }, [focus, prefs.projects, ui.calOff]);

  /** @param {string} id */
  const openProject = (id) => {
    const from = { ...route };
    const prev = new Set(focus);
    if (prev.size && !prev.has(id)) {
      const next = new Set(prev);
      next.add(id);
      focusTo(next);
      act(`${m.project(id).name} added to the project filter`, () => {
        focusTo(prev);
        setRoute(from);
      });
    }
    push({ screen: "project", project: id });
    setRoute({ screen: "project", project: id });
    setLists((l) => ({ ...l, project: newList({ scope: "all", group: l.project.group, sort: l.project.sort, mode: l.project.mode }) }));
    setSel(null);
    setFresh([]);
    load(`project:${id}`);
    load("review");
  };

  // ---- Writes, each with its Undo ----
  /**
   * A change as sent: a task without a status shows as To do, and every
   * task has a status, so the change writes that too (the hub refuses a
   * change that leaves a task without one).
   * @param {TaskItem} t @param {UpdateTaskRequest} c @returns {UpdateTaskRequest}
   */
  const withStatus = (t, c) => (t.status || t.status_option || c.status || c.status_option ? c : { ...c, status: "todo" });
  /** @param {TaskItem} t @param {UpdateTaskRequest} change @param {string} msg @param {UpdateTaskRequest|null} [inverse] @param {ToastAction} [action] */
  const change = (t, change, msg, inverse, action) => {
    if (!t.writable) {
      say("This task's account is read-only in Atrium.", true);
      return;
    }
    const inv = inverse === undefined ? inverseOf(t, change) : inverse;
    const entry = act(inv ? msg : `${msg}${inverse === undefined && change.priority ? " (Atrium cannot clear a priority, so no Undo)" : ""}`, inv ? () => api.updateTask(t.ref, inv).catch((e) => say(message(e), true)) : null, { action });
    api.updateTask(t.ref, withStatus(t, change)).then(
      (id) => entry && ((entry.write = id), byWrite.current.set(id, entry)),
      (e) => say(message(e), true),
    );
  };
  /**
   * A status change that remembers a task finished here, so it shows under
   * Done at once (the hub's open lists no longer carry it), and forgets it
   * when it is reopened.
   * @param {TaskItem} t @param {import("../types/views").TaskStatus} to @param {string} msg
   */
  const setStatus = (t, to, msg) => {
    // Finishing it frees the tasks that only waited for it (ADR 0028).
    const freed = to === "done" ? freedBy(m, t) : [];
    if (freed.length) msg = `${msg} · frees ${freed.length === 1 ? `“${short(freed[0].title, 22)}”` : `${freed.length} tasks`}`;
    const was = t.status_option ? { status_option: t.status_option } : { status: t.status ?? "todo" };
    if (to === "done") kept.current.set(t.ref, { was: t.status ?? "todo", option: t.status_option ?? null, task: { ...t, status: "done", status_option: null, updated_at: new Date().toISOString() }, day: today });
    else kept.current.delete(t.ref);
    bump((n) => n + 1);
    change(t, { status: to }, msg, was, to === "done" ? lastOf(t) ?? startFreed(freed) : undefined);
    const entry = history.current[history.current.length - 1];
    if (entry?.msg === msg) {
      const undo = entry.undo;
      entry.undo = () => {
        kept.current.delete(t.ref);
        bump((n) => n + 1);
        undo();
      };
    }
  };
  /**
   * Finishing a parent's last open subtask offers to finish the parent.
   * @param {TaskItem} t @returns {ToastAction|undefined}
   */
  const lastOf = (t) => {
    const p = t.parent ? m.task(t.parent.ref) : undefined;
    if (!p || !isOpen(p.status) || !p.writable) return undefined;
    const others = (p.subtasks ?? []).filter((l) => l.ref !== t.ref);
    if (!others.every((l) => !isOpen((m.task(l.ref) ?? l).status ?? "todo"))) return undefined;
    return { label: `Mark “${short(p.title, 22)}” done`, run: () => finish(p) };
  };
  /**
   * The one task finishing another freed, offered to start.
   * @param {TaskItem[]} freed @returns {ToastAction|undefined}
   */
  const startFreed = (freed) => {
    const f = freed.length === 1 ? freed[0] : undefined;
    if (!f || !f.writable || f.status === "in_progress") return undefined;
    return { label: `Start “${short(f.title, 22)}”`, run: () => start(f) };
  };
  /** The status box: To do → In progress → Done; Shift steps back. @param {TaskItem} t @param {boolean} [back] */
  const tick = (t, back = false) => {
    if (!t.writable) {
      say("This task's account is read-only in Atrium.", true);
      return;
    }
    const to = stepOf(t.status, back);
    if (!to) {
      say("Already to do. Click to start it.");
      return;
    }
    const verb = to === "done" ? "Done" : to === "in_progress" ? (isOpen(t.status) ? "Started" : "Reopened") : isOpen(t.status) ? "Back to to do" : "Reopened";
    setStatus(t, to, `${verb}: ${short(t.title)}`);
  };
  /** X and "Mark done": straight to Done, or reopened where it was. @param {TaskItem} t */
  const finish = (t) => {
    if (isOpen(t.status)) {
      setStatus(t, "done", `Done: ${short(t.title)}`);
      return;
    }
    const k = kept.current.get(t.ref);
    kept.current.delete(t.ref);
    bump((n) => n + 1);
    change(t, k?.option ? { status_option: k.option } : { status: k?.was ?? "todo" }, `Reopened: ${short(t.title)}`, { status: "done" });
  };
  /** @param {TaskItem} t */
  const start = (t) => change(t, { status: "in_progress" }, `Started: ${short(t.title)}`);
  /** @param {TaskItem} t */
  const cur = (t) => t.status ?? "todo";
  /** Deletes a task (to Notion's trash), held for its Undo: the hub cannot bring it back. @param {TaskItem} t */
  const remove = (t) => {
    if (!t.writable || t.ref.startsWith("new:")) {
      say(t.writable ? "Still being created; delete it in a moment." : "This task's account is read-only in Atrium.", true);
      return;
    }
    if (live.current.sel?.kind === "task" && live.current.sel.ref === t.ref) closePane();
    kept.current.delete(t.ref);
    api.deleteTask(t.ref, UNDO_MS).then((id) => {
      act(`Deleted: ${short(t.title)}`, () => api.cancel(id).then((ok) => !ok && say("Already deleted: restore it from Notion's trash.", true)), { write: id });
    }, (e) => say(message(e), true));
  };
  /** Archives or restores a project on the hub, so every device hides it; Undo does the opposite. @param {string} pid @param {boolean} archived @param {string} msg */
  const archive = (pid, archived, msg) => {
    api.archiveProject(pid, archived).then((id) => {
      act(msg, () => api.archiveProject(pid, !archived).catch((e) => say(message(e), true)), { write: id });
    }, (e) => say(message(e), true));
  };
  /** Moves a task to another project, in its database. @param {TaskItem} t @param {string} pid */
  const move = (t, pid) => {
    const why = m.whyNotMove(t, pid);
    if (why) {
      say(why, true);
      return;
    }
    change(t, { project: pid }, `Moved to ${m.project(pid).name}: ${short(t.title, 30)}`);
    if (!m.inFocus(pid)) say(`${m.project(pid).name} is outside the project filter, so the task left this list.`);
  };

  /** @param {MeetingItem} x @param {UpdateMeetingRequest} c @param {string} msg */
  const updateMeeting = (x, c, msg) => {
    /** @type {UpdateMeetingRequest|null} */
    let inv = {};
    if (c.title !== undefined) inv.title = x.title;
    if (c.start !== undefined || c.end !== undefined || c.date !== undefined || c.end_date !== undefined) {
      if (x.all_day) Object.assign(inv, { date: x.start_date, end_date: x.end_date });
      else Object.assign(inv, { start: x.start, end: x.end });
    }
    if (c.kind !== undefined) inv = x.kind ? { ...inv, kind: x.kind } : null;
    if (inv && (c.project !== undefined || c.clear_project)) Object.assign(inv, x.project ? { project: x.project } : { clear_project: true });
    if (inv && (c.location !== undefined || c.clear_location)) Object.assign(inv, x.location ? { location: x.location } : { clear_location: true });
    // What was added to the page is not taken back.
    if (c.append_body !== undefined || c.body !== undefined) inv = null;
    const back = inv;
    const entry = act(msg, back ? () => api.updateMeeting(x.ref, back).catch((e) => say(message(e), true)) : null);
    api.updateMeeting(x.ref, c).then((id) => entry && ((entry.write = id), byWrite.current.set(id, entry)), (e) => say(message(e), true));
  };
  /** @param {MeetingItem} x */
  const deleteMeeting = (x) => {
    /** @type {CreateMeetingRequest} */
    const again = { title: x.title, calendar: x.calendar };
    if (x.all_day) Object.assign(again, { date: x.start_date, end_date: x.end_date });
    else Object.assign(again, { start: x.start, end: x.end });
    if (x.kind) again.kind = x.kind;
    if (x.project) again.project = x.project;
    if (x.location) again.location = x.location;
    if (sel?.kind === "meeting" && sel.ref === x.ref) closePane();
    const entry = act(`Deleted: ${short(x.title)}`, () => api.createMeeting(again).catch((e) => say(message(e), true)));
    api.deleteMeeting(x.ref).then((id) => entry && ((entry.write = id), byWrite.current.set(id, entry)), (e) => say(message(e), true));
  };
  /** @param {string} id @param {CreateMeetingRequest} req */
  const meetingAdded = (id, req) => {
    /** @type {UndoEntry|null} */
    const entry = act(conn.reachable === false ? "Entry saved on this device; it goes to the hub when it is back" : `Entry added: ${short(req.title)}`, () => {
      if (entry?.created) api.deleteMeeting(entry.created).catch((e) => say(message(e), true));
      else say("Still being created; undo it from its pane in a moment.", true);
    }, { write: id });
  };

  /** The inbox items still to decide, in the order the Inbox shows them. */
  const readyItems = () => (inboxData?.items ?? []).filter((x) => !isSnoozed(x) && shown(ctx, x));
  /** @param {string} id @returns {Selected|null} */
  const nextSuggestion = (id) => {
    const l = readyItems();
    const i = l.findIndex((x) => x.id === id);
    const n = l[i + 1] ?? l[i - 1];
    return n && n.id !== id ? { kind: "suggestion", id: n.id } : null;
  };
  /** Moves the pane on from a decided item. @param {InboxItem} s */
  const leave = (s) => {
    if (sel?.kind === "suggestion" && sel.id === s.id) select(nextSuggestion(s.id), true);
  };
  /** @param {InboxItem} s */
  const accept = (s) => {
    const a = drafts.get(s.id) ?? s.action ?? null;
    if (!a) return;
    if (a.action === "create_task" && (!a.target || !a.project)) {
      select({ kind: "suggestion", id: s.id });
      say("Choose a project for this task first.", true);
      return;
    }
    const sent = a.action === "create_task" ? { ...a, title: (a.title || s.title).trim() } : a;
    const msg = a.action === "create_task" ? `Task created in ${m.project(a.project).name}` : a.action === "update_task" ? `Task changed: ${short(s.title, 30)}` : `Calendar event created: ${short(a.title, 30)}`;
    leave(s);
    api.accept(s.id, drafts.has(s.id) || a.action === "create_task" ? sent : null, UNDO_MS).then((id) => {
      act(msg, () => api.cancel(id).then((ok) => !ok && say("Already sent to the hub: change it where it was written.", true)), { write: id });
    }, (e) => say(message(e), true));
  };
  /** @param {InboxItem} s */
  const dismiss = (s) => {
    leave(s);
    api.dismiss(s.id, UNDO_MS).then((id) => {
      // An email's item can say why it was wrong (ADR 0034).
      const action = s.source.kind === "email" ? { label: "Give a reason", run: () => setReason(s) } : undefined;
      act("Dismissed", () => api.cancel(id).then((ok) => !ok && say("Too late: it was dismissed on the hub.", true)), { write: id, action });
    }, (e) => say(message(e), true));
  };
  /** Sends why a dismissed email's item was wrong. @param {string} item @param {FeedbackRequest} f */
  const feedback = (item, f) => {
    setReason(null);
    api.feedback(item, f).then(() => say("Thanks: the classifier learns from that."), (e) => say(message(e), true));
  };
  /** @param {InboxItem} s @param {HTMLElement} at */
  const snooze = (s, at) =>
    setMenu({
      kind: "i-snooze",
      at,
      pick: (/** @type {string} */ until) => {
        leave(s);
        api.snooze(s.id, until, UNDO_MS).then((id) => {
          act(`Snoozed until ${timeWords(until)}`, () => api.cancel(id).then((ok) => void (!ok && api.snooze(s.id, null))), { write: id });
        }, (e) => say(message(e), true));
      },
    });
  /** @param {InboxItem} s */
  const wake = (s) => api.snooze(s.id, null).then(() => say("Back in the Inbox"), (e) => say(message(e), true));
  /** The New entry sheet for a note: a new Notion entry with its summary. @param {InboxItem} s */
  const addNoteEntry = (s) => setNewMeeting({ day: s.note?.started_at ? isoDate(new Date(s.note.started_at)) : undefined, note: s });
  /**
   * A meeting note's steps. Process hands it to an agent; Push sends the
   * summary to the Notion entry chosen under "Goes to" (the one it matched
   * unless another was picked), or opens the New entry sheet for "new".
   * @param {InboxItem} s @param {"push"|"process"} which
   */
  const step = (s, which) => {
    if (which === "process") return ctx.handoffItem?.(s);
    const n = s.note;
    const meeting = noteTo.get(s.id) ?? n?.meeting ?? "new";
    if (meeting === "new") return addNoteEntry(s);
    const to = allMeetings.find((x) => x.ref === meeting)?.title ?? n?.meeting_title;
    api.pushNote(s.id, meeting !== n?.meeting ? { meeting } : {}).then(
      () => say(`Pushed to Notion${to ? `: ${short(to, 30)}` : ""}`),
      (e) => say(message(e), true),
    );
  };

  /**
   * Creates a task, with Undo. A new task shows under "Just added" unless
   * `fresh` is false (a subtask added in its parent's pane).
   * @param {import("../types/views").CreateTaskRequest} req @param {string|null|undefined} project @param {{ fresh?: boolean, msg?: string }} [o]
   */
  const createTask = async (req, project, o = {}) => {
    const id = await api.createTask(req);
    const fresh = o.fresh !== false;
    if (fresh) setFresh((f) => [...f, { id }]);
    /** @type {UndoEntry|null} */
    const entry = act(conn.reachable === false ? `Saved on this device: ${short(req.title, 30)}` : o.msg ?? `Created in ${m.project(project).name}: ${short(req.title, 30)}`, () => {
      setFresh((f) => f.filter((x) => x.id !== id));
      if (entry?.created) api.deleteTask(entry.created).catch((e) => say(message(e), true));
      else say("Still being created; delete it from its pane in a moment.", true);
    }, { write: id, open: fresh ? id : undefined });
    return id;
  };
  /**
   * The notes' to-dos as subtasks, in order (done ones done), and the notes
   * without them; one Undo deletes them again and puts the notes back.
   * @param {TaskItem} t @param {{ title: string, done: boolean }[]} items @param {{ markdown: string, version: string, was: string }} body
   */
  const makeSubtasks = async (t, items, body) => {
    /** @type {UndoEntry[]} */
    const made = [];
    for (const it of items) {
      const id = await api.createTask({ title: it.title, parent: t.ref, project: t.project ?? undefined, status: it.done ? "done" : "todo" });
      /** @type {UndoEntry} */
      const e = { msg: "", undo: () => {}, write: id };
      byWrite.current.set(id, e);
      made.push(e);
    }
    api.updateTask(t.ref, withStatus(t, { body: body.markdown, body_version: body.version })).catch((e) => say(message(e), true));
    act(`${items.length} ${items.length === 1 ? "to-do is a subtask" : "to-dos are subtasks"} now`, () => {
      for (const e of made) if (e.created) api.deleteTask(e.created).catch((x) => say(message(x), true));
      api.updateTask(t.ref, { body: body.was }).catch((x) => say(message(x), true));
    });
  };

  const refresh = () => {
    const names = new Set(["today", "tasks", "inbox", "projects", "calendar", ...loaded.current]);
    for (const n of names) api.refresh(n).then(put, () => {});
    say("Reading everything from the hub again");
  };

  // ---- Fresh tasks: the placeholder until the hub answers, then the task ----
  const freshRefs = fresh.map((f) => f.ref ?? marks.find((x) => x.id === f.id)?.target).filter((r) => !!r);

  /** @type {Ctx & import("./inbox.js").InboxCtx} */
  const ctx = {
    m, tier, screen: route.screen, sel, select, openProject, go,
    follow, back: trail.length ? back : null, trail,
    mark: (target) => marks.find((x) => x.target === target),
    // The same button again closes its menu.
    menu: (req) => setMenu((cur) => (cur && cur.kind === req.kind && cur.ref === req.ref && cur.at === req.at && req.at instanceof HTMLElement ? null : req)),
    closeMenu: () => setMenu(null),
    change, tick, finish, start, remove, move, archive, drag, setDrag, updateMeeting, deleteMeeting,
    unfolded,
    fold: (ref, open) => setUnfolded((u) => {
      const n = new Set(u);
      if (open ?? !n.has(ref)) n.add(ref);
      else n.delete(ref);
      return n;
    }),
    create: (req, o) => createTask(req, req.project ?? null, o).catch((e) => (say(message(e), true), null)),
    makeSubtasks: (t, items, body) => void makeSubtasks(t, items, body).catch((e) => say(message(e), true)),
    newTask: (preset) => {
      setMenu(null);
      setPalette(false);
      const listScope = route.screen === "tasks" ? lists.tasks.scope : route.screen === "project" ? lists.project.scope : route.screen === "today" ? todayScope : "mine";
      setNewTask({ mine: preset?.who ? preset.who === me : listScope === "mine", ...preset });
    },
    newMeeting: (day) => setNewMeeting({ day }),
    handoff: (t) => {
      setMenu(null);
      setPalette(false);
      setHandoff(t.ref);
    },
    toast: say,
    act: (msg, undo, o) => {
      act(msg, undo ? () => { undo(); bump((n) => n + 1); } : null, o);
      bump((n) => n + 1);
    },
    open: (url) => api.openUrl(url).catch((e) => say(message(e), true)),
    kept: kept.current, cur, relevant,
    ui, setUi,
    collapsed, expanded,
    toggle: (id) => setCollapsed((c) => { const n = new Set(c); n.has(id) ? n.delete(id) : n.add(id); return n; }),
    expand: (id) => setExpanded((c) => new Set(c).add(id)),
    prefs, savePrefs,
    fresh: /** @type {string[]} */ (freshRefs),
    offline: conn.reachable === false,
    lists,
    setList: (key, patch) => setLists((l) => ({ ...l, [key]: { ...l[key], ...patch } })),
    setFocus,
    drafts, edited,
    setDraft: (id, d, field) => {
      setDrafts((x) => new Map(x).set(id, d));
      setEdited((x) => new Map(x).set(id, new Set([...(x.get(id) ?? []), field])));
    },
    accept, dismiss, snooze, wake, step,
    noteTo, setNoteTo: (id, to) => setNoteTo((x) => new Map(x).set(id, to)), addNoteEntry,
    meetings: allMeetings,
    handoffItem: (s) => {
      setMenu(null);
      setPalette(false);
      setHandoff(`item:${s.id}`);
    },
    calName: (ref) => calendarData?.calendars.find((c) => c.ref === ref)?.name ?? ref.split(":").slice(-1)[0],
  };

  // ---- Keyboard: one cursor; keys act on the focused row, else the open task ----
  useEffect(() => {
    const key = (/** @type {KeyboardEvent} */ e) => {
      const mod = e.metaKey || e.ctrlKey;
      const k = e.key.toLowerCase();
      const el = /** @type {HTMLElement} */ (e.target);
      const typing = el.matches?.("input, textarea, select, [contenteditable=true]");
      if (mod && k === "k") {
        e.preventDefault();
        setMenu(null);
        setPalette((p) => !p);
        return;
      }
      if (mod && k === "z" && !typing) {
        e.preventDefault();
        undoEntry(history.current[history.current.length - 1]);
        return;
      }
      if (mod && k === "r") {
        e.preventDefault();
        refresh();
        return;
      }
      if (mod && e.key === "[" && !typing && trail.length) {
        e.preventDefault();
        back();
        return;
      }
      if (mod && k === "n") {
        e.preventDefault();
        ctx.newTask();
        return;
      }
      // ⌘⌫ deletes the focused row's task, else the open one.
      if (mod && k === "backspace" && !typing && !menu && !palette && !newTask && !newMeeting && !handoff) {
        const r = el.closest?.("[data-row]")?.getAttribute("data-row");
        const t = r?.startsWith("task:") ? m.task(r.slice(5)) : sel?.kind === "task" ? m.task(sel.ref) : undefined;
        if (t) {
          e.preventDefault();
          remove(t);
        }
        return;
      }
      if (k === "escape") {
        if (menu) closeMenu();
        else if (palette) setPalette(false);
        else if (newTask) setNewTask(null);
        else if (newMeeting) setNewMeeting(null);
        else if (handoff) setHandoff(null);
        else if (typing) el.blur();
        else if (sel) closePane();
        return;
      }
      if (typing || mod || e.altKey || menu || palette || newTask || newMeeting || handoff) return;
      const row = el.closest?.("[data-row]");
      const rowTask = row?.getAttribute("data-row")?.startsWith("task:") ? m.task(/** @type {string} */ (row.getAttribute("data-row")).slice(5)) : undefined;
      const kt = rowTask ?? (sel?.kind === "task" ? m.task(sel.ref) : undefined);
      // In the Inbox: ↵ accepts, H hands off, E dismisses, S snoozes; P and
      // R push and process a note. Not while a button has the focus.
      if (sel?.kind === "suggestion" && "ehspr".includes(k.length === 1 ? k : "-") || (sel?.kind === "suggestion" && k === "enter")) {
        const s = inboxItems.find((x) => sel?.kind === "suggestion" && x.id === sel.id);
        const note = s?.kind === "meeting_note";
        const open = s?.state !== "done";
        const run = !s || el.closest("button") ? null
          : k === "e" && open ? () => dismiss(s)
          : k === "s" && open ? () => snooze(s, /** @type {HTMLElement} */ (document.querySelector(".detail .actions .ib") ?? document.querySelector(`[data-row="sugg:${s.id}"] .actions .ib`) ?? el))
          : note && k === "p" && !s.steps?.pushed_at ? () => step(s, "push")
          : note && k === "r" && !s.steps?.processing_since ? () => step(s, "process")
          : !note && k === "enter" ? () => accept(s)
          : !note && k === "h" ? () => ctx.handoffItem?.(s)
          : null;
        if (run) {
          e.preventDefault();
          run();
          return;
        }
      }
      if ((k === "enter" || k === " ") && row && el === row) {
        e.preventDefault();
        row.dispatchEvent(new MouseEvent("click", { bubbles: true }));
        return;
      }
      if (k === "n") {
        e.preventDefault();
        ctx.newTask();
      } else if (k === "f" && route.screen !== "settings") {
        const at = document.getElementById("focus");
        if (at) {
          e.preventDefault();
          setMenu({ kind: "focus", at });
        }
      } else if (kt && kt.writable && k.length === 1 && "xsdtpamb".includes(k)) {
        e.preventDefault();
        if (k === "x") finish(kt);
        else if (k === "m") rowMenu("t-move", kt);
        else if (k === "b") {
          // The pane's own Add knows its Waiting On note, for "Not a task".
          const add = !rowTask && document.getElementById("task-blocker");
          if (add) add.click();
          else if (m.dbOf(kt)?.dependency_field && !kt.ref.startsWith("new:")) rowMenu("t-blocker", kt);
        }
        else if (k === "t") change(kt, { due: today }, "Due today");
        else if (k === "s" && kt.status === "todo") start(kt);
        else rowMenu({ d: "t-due", p: "t-pri", a: "t-who", s: "t-status" }[k] ?? "t-status", kt);
      } else if (kt && kt.writable && k === "h" && ctx.handoff && !kt.ref.startsWith("new:")) {
        e.preventDefault();
        ctx.handoff(kt);
      } else if (k === "/") {
        const q = document.getElementById(route.screen === "project" ? "q-project" : "q-tasks");
        if (q) {
          e.preventDefault();
          q.focus();
        }
      } else if (k === "j" || k === "k") {
        e.preventDefault();
        const rows = /** @type {HTMLElement[]} */ ([...document.querySelectorAll('.main [data-row^="task:"], .main [data-row^="sugg:"]')]);
        let at = row ? rows.indexOf(/** @type {HTMLElement} */ (row)) : -1;
        if (at < 0 && sel) at = rows.findIndex((r) => r.dataset.row === (sel.kind === "suggestion" ? `sugg:${sel.id}` : `${sel.kind}:${sel.ref}`));
        const nx = rows[Math.max(0, Math.min(rows.length - 1, at + (k === "j" ? 1 : -1)))];
        if (!nx) return;
        nx.focus({ preventScroll: true });
        nx.scrollIntoView({ block: "nearest" });
        // A docked or open pane follows; an overlay waits for Enter.
        const [type, id] = /** @type {string} */ (nx.dataset.row).split(/:(.*)/);
        if (paneMode === "docked" || sel) setSel(type === "sugg" ? { kind: "suggestion", id } : { kind: "task", ref: id });
      } else {
        const v = /** @type {Record<string, Screen>} */ ({ 1: "today", 2: "inbox", 3: "tasks", 4: "calendar", 5: "review" })[k];
        if (v) go(v);
      }
    };
    addEventListener("keydown", key);
    return () => removeEventListener("keydown", key);
  });

  /** A task's menu from the keyboard or the palette, at its row or in its pane. @param {string} kind @param {TaskItem} t */
  const rowMenu = (kind, t) => {
    // In the pane: under its chip, or under + while the task has none.
    const chip = /** @type {Record<string, string>} */ ({ "t-status": "task-status", "t-pri": "task-priority", "t-due": "task-due", "t-who": "task-people", "t-move": "task-project", "t-size": "task-size", "t-blocker": "task-blocker" })[kind];
    const at = /** @type {HTMLElement|null} */ (document.querySelector(`.main [data-row="task:${CSS.escape(t.ref)}"] .rend`) ?? document.querySelector(`.main [data-row="task:${CSS.escape(t.ref)}"]`)
      ?? (chip ? document.getElementById(chip) : null) ?? document.querySelector(".detail #task-add, .detail .chips"));
    if (at) setMenu({ kind, at, ref: t.ref });
  };
  /** Closing a menu gives the focus back to what opened it. */
  const closeMenu = () => {
    quiet.current = Date.now();
    const at = menu?.at;
    const ref = menu?.ref;
    setMenu(null);
    setTimeout(() => {
      if (at instanceof HTMLElement && at.isConnected && at.matches("button, input, [tabindex]")) at.focus({ preventScroll: true });
      else if (ref) /** @type {HTMLElement|null} */ (document.querySelector(`[data-row="task:${CSS.escape(ref)}"]`))?.focus({ preventScroll: true });
    });
  };
  ctx.closeMenu = closeMenu;

  // When the focused row leaves the list, the focus goes to the row that took its place.
  const lastRow = useRef({ at: -1, row: "" });
  useEffect(() => {
    const f = (/** @type {FocusEvent} */ e) => {
      const el = /** @type {HTMLElement} */ (e.target);
      const rows = [...document.querySelectorAll(".main [data-row]")];
      const at = rows.indexOf(el);
      lastRow.current = at >= 0 ? { at, row: el.dataset.row ?? "" } : { at: -1, row: "" };
    };
    document.addEventListener("focusin", f);
    return () => document.removeEventListener("focusin", f);
  }, []);
  useLayoutEffect(() => {
    const last = lastRow.current;
    if (document.activeElement !== document.body || last.at < 0 || menu || palette || newTask) return;
    const rows = /** @type {HTMLElement[]} */ ([...document.querySelectorAll(".main [data-row]")]);
    const el = rows.find((r) => r.dataset.row === last.row) ?? rows[Math.min(last.at, rows.length - 1)];
    el?.focus({ preventScroll: true });
  });

  // ---- The pane: docked from 1180 px (Today from where two columns still fit), else over the list ----
  const selTask = sel?.kind === "task" ? m.task(sel.ref) : undefined;
  const selMeeting = sel?.kind === "meeting" ? allMeetings.find((x) => x.ref === sel.ref) : undefined;
  const selSugg = sel?.kind === "suggestion" ? inboxItems.find((x) => x.id === sel.id) : undefined;
  const paneMode = narrow ? "full" : route.screen === "calendar" ? "cal" : width >= 1180 && (route.screen !== "today" || width - sw - 400 >= 760) ? "docked" : "drawer";
  const paneDay = selMeeting ? (selMeeting.all_day ? selMeeting.start_date : new Date(selMeeting.start).toISOString().slice(0, 10)) : selTask?.due;
  const paneLeft = paneMode === "cal" && cal.mode !== "agenda" && paneDay ? (Math.round((Date.parse(paneDay) - Date.parse(weekStart)) / 864e5) % 7 + 7) % 7 >= 4 : false;
  const pane = selTask
    ? html`<${TaskPane} key=${selTask.ref} task=${selTask} ctx=${ctx} onClose=${closePane} />`
    : selMeeting
      ? html`<${MeetingPane} key=${selMeeting.ref} m=${selMeeting} ctx=${ctx} calendars=${calendarData?.calendars ?? []} onClose=${closePane} />`
      : selSugg
        ? html`<${ItemPane} key=${selSugg.id} s=${selSugg} items=${inboxItems} ctx=${ctx} onClose=${closePane} />`
        : null;
  const paneCls = paneMode === "full" ? "full" : paneMode === "docked" ? "" : paneMode === "cal" ? `drawer cal${paneLeft ? " left" : ""}` : "drawer";
  // A tap outside the pane only closes it: the tap does nothing else. With
  // a mouse, a click on another row still opens that one instead.
  useEffect(() => {
    if (!pane || paneMode === "full") return;
    const click = (/** @type {MouseEvent} */ e) => {
      const t = /** @type {HTMLElement} */ (e.target);
      if (!t.isConnected || t.closest(".detail, .pop, .scrim, .veil, .toast")) return;
      if (/** @type {PointerEvent} */ (e).pointerType === "mouse" && t.closest("[data-row]")) return;
      if (live.current.menu || HELD.eat || Date.now() - quiet.current < 400) return;
      e.stopPropagation();
      e.preventDefault();
      closePane();
    };
    document.addEventListener("click", click, true);
    return () => document.removeEventListener("click", click, true);
  }, [!!pane, paneMode]);
  // The click that ends a press which closed a menu (eatClick) is swallowed;
  // the next press, or one that turns into a scroll, ends that.
  useEffect(() => {
    const reset = () => (HELD.eat = false);
    addEventListener("pointerdown", reset, true);
    addEventListener("pointercancel", reset, true);
    return () => {
      removeEventListener("pointerdown", reset, true);
      removeEventListener("pointercancel", reset, true);
    };
  }, []);

  // ---- The main column ----
  const inboxCount = inboxData ? readyItems().length : todayData?.inbox ?? 0;
  const waiting = marks.filter((x) => x.text != null);
  const screen = route.screen;
  const body =
    screen === "today"
      ? html`<${Today} ctx=${ctx} scope=${todayScope} setScope=${(/** @type {Scope} */ s) => setUi("todayScope", s)}
          meetings=${todayData?.meetings ?? []} later=${calendarData?.meetings ?? []} inbox=${inboxCount} loaded=${!!tasksData}
          stack=${stack} calendar=${todayData?.calendar !== false} note=${todayData?.note} truncated=${!!tasksData?.truncated} />`
      : screen === "tasks"
        ? html`<${Tasks} ctx=${ctx} loaded=${!!tasksData} truncated=${!!tasksData?.truncated} />`
        : screen === "calendar"
          ? html`<${Calendar} ctx=${ctx} meetings=${calMeetings} loaded=${monthViews.every((v) => !!v)} available=${monthViews.every((v) => v?.available !== false)}
              cal=${cal} setCal=${(/** @type {Partial<CalState>} */ c) => setCalState({ ...cal, ...c })} truncated=${monthViews.some((v) => v?.truncated)} />`
          : screen === "inbox"
            ? html`<${Inbox} data=${inboxData} waiting=${waiting} ctx=${ctx} />`
            : screen === "review"
              ? html`<${Review} ctx=${ctx} data=${reviewData} scope=${scopes.review} setScope=${(/** @type {Scope} */ s) => setScopes({ ...scopes, review: s })} />`
              : screen === "settings"
                ? html`<${Settings} ctx=${ctx} tab=${settingsTab} setTab=${setSettingsTab} conn=${conn} info=${info} calendars=${calendarData?.calendars ?? []} onRefresh=${refresh} />`
                : screen === "project" && route.project
                  ? html`<${Project} ctx=${ctx} id=${route.project} data=${projectData} meetings=${[...calMeetings, ...allMeetings]} />`
                  : html`<${Projects} ctx=${ctx} />`;

  const status = statusLine(conn);
  const banner = !conn.configured
    ? html`<div class="banner"><b>Not connected.</b><span>Pair this device with your hub to see your tasks.</span>
        <button class="lnk" onClick=${() => { go("settings"); setSettingsTab("connection"); }}>Connect</button></div>`
    : conn.reachable === false
      ? html`<div class="banner off"><b>Offline.</b><span>${status.detail}. Changes are kept on this device and sent when the hub is back.</span></div>`
      : null;
  const t = toast;
  const toastEl =
    t &&
    html`<div class=${`toast${t.bad ? " bad" : ""}`} role="status"
        onMouseEnter=${() => t.entry && !t.paused && setToast({ ...t, paused: Date.now() })}
        onMouseLeave=${() => t.paused && setToast({ ...t, at: t.at + (Date.now() - t.paused), paused: undefined })}>
      <button class="tx" onClick=${() => setToast(null)} title="Dismiss" aria-label="Dismiss">${ICON.x}</button>
      <span>${t.msg}</span>
      ${t.open && freshOpen(t.open) && html`<button onClick=${() => { const r = freshOpen(t.open ?? ""); if (r) select({ kind: "task", ref: r }); }}>Open</button>`}
      ${t.action && html`<button onClick=${() => { const a = t.action; setToast(null); a?.run(); }}>${t.action.label}</button>`}
      ${t.entry && html`<button onClick=${() => undoEntry(t.entry)}>Undo</button><i class="bar" style=${`--ms:${t.ms}ms;animation-delay:-${(t.paused ?? Date.now()) - t.at}ms;animation-play-state:${t.paused ? "paused" : "running"}`}></i>`}
    </div>`;
  /** The task a "Just added" message opens, once it has a ref. @param {string} writeId */
  function freshOpen(writeId) {
    const f = fresh.find((x) => x.id === writeId);
    return f?.ref ?? null;
  }
  const noteEl = note && html`<div class=${`toast note${note.bad ? " bad" : ""}`} role="status">
      <button class="tx" onClick=${() => setNote(null)} title="Dismiss" aria-label="Dismiss">${ICON.x}</button><span>${note.msg}</span></div>`;
  const handoffTask = handoff && !handoff.startsWith("item:") ? m.task(handoff) : undefined;
  const handoffItem = handoff?.startsWith("item:") ? inboxItems.find((x) => `item:${x.id}` === handoff) : undefined;
  const overlays = html`
    ${palette && html`<${Palette} ctx=${ctx} meetings=${allMeetings} onClose=${() => setPalette(false)}
      theme=${() => setUi("theme", document.documentElement.dataset.theme === "dark" || (!document.documentElement.dataset.theme && matchMedia("(prefers-color-scheme: dark)").matches) ? "light" : "dark")}
      rowFor=${(/** @type {string} */ kind) => selTask && setTimeout(() => rowMenu(kind, selTask))} />`}
    ${reason && html`<${Reason} key=${reason.id} item=${reason} onClose=${() => setReason(null)}
      onSend=${(/** @type {FeedbackRequest} */ f) => feedback(reason.id, f)} />`}
    ${newTask && html`<${NewTask} ctx=${ctx} preset=${newTask} page=${route.screen === "project" ? route.project : null} onClose=${() => setNewTask(null)} onCreate=${createTask} />`}
    ${handoffTask && html`<${Handoff} key=${handoffTask.ref} task=${handoffTask} ctx=${ctx} onClose=${() => setHandoff(null)}
      onStarted=${(/** @type {import("../types/views").HandoffStarted} */ s) => {
        if (s.job != null) {
          handoffJobs.current.set(s.job, handoffTask.title);
          say(`Sent to ${s.machine ?? "the other machine"}: ${short(handoffTask.title, 30)}`);
        } else if (s.warning) say(`Started in T3, but ${s.warning}`, true);
        else say(`Started in T3${s.branch ? ` on ${s.branch}` : ""}: ${short(handoffTask.title, 30)}`);
      }} />`}
    ${handoffItem && html`<${Handoff} key=${handoffItem.id} item=${handoffItem} ctx=${ctx} onClose=${() => setHandoff(null)}
      onStarted=${(/** @type {import("../types/views").HandoffStarted} */ s) => {
        // A note stays, being processed; a suggestion leaves.
        if (handoffItem.kind !== "meeting_note") leave(handoffItem);
        if (s.job != null) {
          handoffJobs.current.set(s.job, handoffItem.title);
          say(`Sent to ${s.machine ?? "the other machine"}: ${short(handoffItem.title, 30)}`);
        } else if (s.warning) say(`Started in T3, but ${s.warning}`, true);
        else {
          const link = s.link;
          act(`${handoffItem.kind === "meeting_note" ? "Processing" : "Handed off"}: ${short(handoffItem.title, 30)}`, null, link ? { action: { label: "Open in T3", run: () => api.openUrl(link).catch((e) => say(message(e), true)) } } : {});
        }
      }} />`}
    ${newMeeting && html`<${NewMeeting} calendars=${calendarData?.calendars ?? []} ctx=${ctx} day=${newMeeting.day} note=${newMeeting.note} onClose=${() => setNewMeeting(null)} onAdded=${meetingAdded} />`}
    ${menu && html`<${Menu} key=${`${menu.kind}:${menu.ref ?? ""}`} req=${menu} ctx=${ctx} onClose=${closeMenu} />`}
    ${noteEl}${toastEl}`;

  return html`
    <div class=${`app ${tier}`} onClickCapture=${(/** @type {Event} */ e) => {
      // Not the click that ends a long press, or a press that closed a menu.
      if (Date.now() - HELD.at < 450 || HELD.eat) {
        HELD.eat = false;
        e.stopPropagation();
        e.preventDefault();
      }
    }}>
      ${!narrow && html`<${Sidebar} ctx=${ctx} project=${route.project} inbox=${inboxCount} conn=${conn} />`}
      <main class="main">
        <${TopBar} ctx=${ctx} onSearch=${() => setPalette(true)} />
        ${banner}
        ${!projectsData && !tasksData && conn.configured && conn.reachable === false
          ? html`<div class="vbody"><${Empty} title="Nothing loaded yet">The hub could not be reached and nothing is cached on this device yet.<//></div>`
          : body}
      </main>
      ${pane && html`<aside class=${`detail ${paneCls}`} style=${paneMode === "cal" ? `top:${calTop()}px` : undefined}>${pane}</aside>`}
      ${TOUCH && !(pane && narrow) && html`<${Pull} refresh=${refresh} />`}
      ${narrow && !pane && route.screen !== "settings" && html`<${Fab} ctx=${ctx} />`}
      ${narrow && !pane && html`<${TabBar} ctx=${ctx} inbox=${inboxCount} />`}
      ${overlays}
    </div>`;
}

/** On Calendar the pane lies over the grid, below the toolbar. */
function calTop() {
  const vb = /** @type {HTMLElement|null} */ (document.querySelector(".main .vbody"));
  return vb ? vb.offsetTop : 0;
}

const root = document.getElementById("app");
if (root) render(html`<${App} />`, root);
