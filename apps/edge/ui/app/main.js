// @ts-check
// The dashboard (ADR 0013): Today, Calendar, Inbox and Projects, with a
// task, calendar entry or suggestion pane. Wide windows get a sidebar and a detail pane; phones and
// narrow windows get tabs and screens pushed on top (Android's back button
// pops them).
//
// Data flows one way: commands answer with cached views, Rust fetches and
// emits `views:changed`, and we read the changed views with `peek`. Writes
// go through Rust too, which applies them to the views at once.

import { html, render, useCallback, useEffect, useMemo, useRef, useState } from "../vendor/preact-htm.js";
import { api, events, message } from "./bridge.js";
import { Calendar, MeetingPane, NewMeeting } from "./calendar.js";
import { longDate, shortDate, today as localToday } from "./format.js";
import { Inbox } from "./inbox.js";
import { Dot, ICON } from "./parts.js";
import { Project, Projects } from "./projects.js";
import { QuickAdd } from "./quickadd.js";
import { Settings, statusLine } from "./settings.js";
import { draftOf, SuggestionPane } from "./suggestion.js";
import { TaskPane } from "./task.js";
import { Today } from "./today.js";

/**
 * @typedef {import("../types/views").View} View
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").AppInfo} AppInfo
 * @typedef {import("../types/views").FormOptions} FormOptions
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").Suggestion} Suggestion
 * @typedef {import("../types/views").TaskDraft} TaskDraft
 * @typedef {import("../types/views").TodayView} TodayView
 * @typedef {import("../types/views").InboxView} InboxView
 * @typedef {import("../types/views").ProjectsView} ProjectsView
 * @typedef {import("../types/views").ProjectView} ProjectView
 * @typedef {import("../types/views").CalendarView} CalendarView
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").Tab} Tab
 * @typedef {import("./parts.js").Selected} Selected
 */

const WIDE = window.matchMedia("(min-width: 760px)");

/** @template {import("../types/views").ViewData} T @param {View|undefined} v @returns {T|null} */
const dataOf = (v) => /** @type {T|null} */ (v?.data ?? null);

function useWide() {
  const [wide, setWide] = useState(WIDE.matches);
  useEffect(() => {
    const f = () => setWide(WIDE.matches);
    WIDE.addEventListener("change", f);
    return () => WIDE.removeEventListener("change", f);
  }, []);
  return wide;
}

function App() {
  const wide = useWide();
  const [views, setViews] = useState(/** @type {Record<string, View>} */ ({}));
  const [conn, setConn] = useState(/** @type {Connection} */ ({ configured: true, live: false, queued: 0 }));
  const [info, setInfo] = useState(/** @type {AppInfo|null} */ (null));
  const [options, setOptions] = useState(/** @type {FormOptions|null} */ (null));
  const [tab, setTab] = useState(/** @type {Tab} */ ("today"));
  const [project, setProject] = useState(/** @type {string|null} */ (null));
  const [selected, setSelected] = useState(/** @type {Selected|null} */ (null));
  const [sheet, setSheet] = useState(false);
  const [meetingSheet, setMeetingSheet] = useState(false);
  const [toast, setToast] = useState(/** @type {{ text: string, bad?: boolean }|null} */ (null));

  // What the event listeners need to see without re-subscribing.
  const loaded = useRef(/** @type {Set<string>} */ (new Set()));
  const labels = useRef(/** @type {Map<string, string>} */ (new Map()));
  const nav = useRef({ selected });
  nav.current = { selected };

  const show = useCallback((/** @type {string} */ text, bad = false) => setToast({ text, bad }), []);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), toast.bad ? 6000 : 3000);
    return () => clearTimeout(t);
  }, [toast]);

  const put = (/** @type {View} */ v) => setViews((prev) => ({ ...prev, [v.key]: v }));
  const load = useCallback((/** @type {string} */ name) => {
    loaded.current.add(name);
    api.view(name).then(put, (e) => show(message(e), true));
  }, []);

  // Start: app info, connection, the main views, and the live events.
  useEffect(() => {
    api.info().then(setInfo);
    api.connection().then((c) => {
      setConn(c);
      if (!c.configured) setTab("settings");
    });
    api.formOptions().then(setOptions);
    for (const v of ["today", "calendar", "inbox", "projects"]) load(v);
    const subs = [
      events.viewsChanged((names) => {
        for (const n of names) if (loaded.current.has(n)) api.peek(n).then(put);
      }),
      events.connectionChanged((c) => {
        setConn((old) => {
          // Freshly paired: the lists for editing suggestions may be new.
          if (c.configured && (!old.configured || old.hub_url !== c.hub_url)) api.formOptions().then(setOptions);
          return c;
        });
      }),
      events.writeSettled((s) => {
        const label = labels.current.get(s.id);
        labels.current.delete(s.id);
        if (!s.ok) show(`Not saved: ${s.error ?? "the hub refused the change"}`, true);
        else if (label) show(label);
      }),
      events.pairFailed((e) => show(`Pairing failed: ${e}`, true)),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, []);

  useEffect(() => {
    if (project) load(`project:${project}`);
  }, [project]);

  // Phones: each pushed screen (a project, a task) is a history entry that
  // remembers what it shows, so the back button restores the one below.
  useEffect(() => {
    const pop = (/** @type {PopStateEvent} */ e) => {
      setSelected(e.state?.selected ?? null);
      setProject(e.state?.project ?? null);
    };
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  }, []);
  /** @param {Selected|null} sel @param {string|null} proj */
  const push = (sel, proj) => {
    if (!wide) history.pushState({ depth: (history.state?.depth ?? 0) + 1, selected: sel, project: proj }, "");
  };
  const back = () => (wide ? (selected ? setSelected(null) : setProject(null)) : history.back());

  const todayData = dataOf(/** @type {View|undefined} */ (views.today));
  const inboxData = /** @type {InboxView|null} */ (dataOf(views.inbox));
  const projectsData = /** @type {ProjectsView|null} */ (dataOf(views.projects));
  const projectData = project ? /** @type {ProjectView|null} */ (dataOf(views[`project:${project}`])) : null;
  const calendarData = /** @type {CalendarView|null} */ (dataOf(views.calendar));
  const today = /** @type {TodayView|null} */ (todayData)?.date ?? localToday();
  const marks = Object.values(views)[0]?.pending ?? [];

  const people = useMemo(() => {
    const m = new Map();
    for (const p of options?.people ?? []) m.set(p.id, p.name);
    for (const p of projectsData?.people ?? []) m.set(p.id, p.name);
    return m;
  }, [options, projectsData]);
  const me = projectsData?.me ?? /** @type {TodayView|null} */ (todayData)?.me ?? options?.me ?? null;

  /** @param {TaskItem} t @param {import("../types/views").UpdateTaskRequest} change */
  const update = (t, change) => {
    api.updateTask(t.ref, change).catch((e) => show(message(e), true));
  };

  /** @param {MeetingItem} m @param {import("../types/views").UpdateMeetingRequest} change */
  const updateMeeting = (m, change) => {
    api.updateMeeting(m.ref, change).catch((e) => show(message(e), true));
  };
  /** @param {MeetingItem} m */
  const deleteMeeting = (m) => {
    api.deleteMeeting(m.ref).then(
      (id) => labels.current.set(id, `Deleted: ${m.title}`),
      (e) => show(message(e), true),
    );
    if (selected?.kind === "meeting" && selected.ref === m.ref) back();
  };

  /** @type {Ctx} */
  const ctx = {
    today,
    wide,
    me,
    person: (id) => (people.get(id) ?? id) + (id === me ? " (me)" : ""),
    project: (id) => (id ? projectsData?.projects.find((p) => p.id === id) : undefined),
    projects: () => projectsData?.projects ?? [],
    peopleOf: (id) => {
      const p = id ? projectsData?.projects.find((p) => p.id === id) : undefined;
      return p?.people.length ? p.people : [...people.keys()];
    },
    mark: (target) => marks.find((m) => m.target === target),
    selected,
    select: (s) => {
      if (s && !selected) push(s, project);
      setSelected(s);
    },
    openProject: (id) => {
      setTab("projects");
      setSelected(null);
      if (project !== id) push(null, id);
      setProject(id);
    },
    go: (t) => {
      // Back to the bottom of the stack, then switch.
      const depth = wide ? 0 : (history.state?.depth ?? 0);
      if (depth) history.go(-depth);
      setTab(t);
      setProject(null);
      setSelected(null);
    },
    update,
    updateMeeting,
    deleteMeeting,
    toast: show,
  };

  /** @param {Suggestion} s @param {TaskDraft} [draft] */
  const accept = (s, draft) => {
    const d = draft ?? draftOf(s);
    if (!d.target) {
      ctx.select({ kind: "suggestion", id: s.id });
      show("Choose a database for this task first.", true);
      return;
    }
    api.accept(s.id, d).then(
      (id) => labels.current.set(id, `Task created: ${d.title}`),
      (e) => show(message(e), true),
    );
    if (selected?.kind === "suggestion" && selected.id === s.id) back();
  };
  /** @param {Suggestion} s */
  const dismiss = (s) => {
    api.dismiss(s.id).catch((e) => show(message(e), true));
    if (selected?.kind === "suggestion" && selected.id === s.id) back();
    show("Suggestion dismissed");
  };
  const refresh = () => {
    const names = [tab === "projects" && project ? `project:${project}` : tab, "today", "calendar", "inbox", "projects"];
    for (const n of new Set(names)) {
      if (n !== "settings") api.refresh(n).then(put, (e) => show(message(e), true));
    }
  };

  // Keyboard on the desktop: ⌘N new task (a new entry on the Calendar),
  // ⌘R refresh, Esc closes the pane.
  useEffect(() => {
    const key = (/** @type {KeyboardEvent} */ e) => {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === "n") {
        e.preventDefault();
        if (tab === "calendar") setMeetingSheet(true);
        else setSheet(true);
      } else if (mod && e.key.toLowerCase() === "r") {
        e.preventDefault();
        refresh();
      } else if (e.key === "Escape" && !sheet && !meetingSheet && nav.current.selected) setSelected(null);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });

  // ---- What is selected ----
  const allTasks = [/** @type {TodayView|null} */ (todayData)?.tasks ?? [], projectData?.tasks ?? []].flat();
  for (const [k, v] of Object.entries(views)) if (k.startsWith("project:") && v.data?.view === "project") allTasks.push(...v.data.tasks);
  const selTask = selected?.kind === "task" ? allTasks.find((t) => t.ref === selected.ref) : undefined;
  const selSugg = selected?.kind === "suggestion" ? inboxData?.suggestions.find((s) => s.id === selected.id) : undefined;
  const allMeetings = [/** @type {TodayView|null} */ (todayData)?.meetings ?? [], calendarData?.meetings ?? []].flat();
  const selMeeting = selected?.kind === "meeting" ? allMeetings.find((m) => m.ref === selected.ref) : undefined;
  const open = (/** @type {string} */ url) => api.openUrl(url).catch((e) => show(message(e), true));
  const pane = selTask
    ? html`<${TaskPane} key=${selTask.ref} task=${selTask} ctx=${ctx} onOpen=${open} />`
    : selMeeting
      ? html`<${MeetingPane} key=${selMeeting.ref} m=${selMeeting} ctx=${ctx} calendars=${calendarData?.calendars ?? []} onOpen=${open} />`
    : selSugg
      ? html`<${SuggestionPane} key=${selSugg.id} s=${selSugg} ctx=${ctx} options=${options} onAccept=${accept} onDismiss=${dismiss} />`
      : null;

  // ---- The main column ----
  const inboxCount = (inboxData?.suggestions.length ?? /** @type {TodayView|null} */ (todayData)?.inbox ?? 0);
  const waiting = marks.filter((m) => m.text != null);
  const proj = project ? ctx.project(project) : undefined;
  /** @type {[string, string]} */
  const [title, sub] =
    tab === "today"
      ? ["Today", longDate(today)]
      : tab === "calendar"
        ? ["Calendar", calendarData ? `${shortDate(calendarData.from)} – ${shortDate(calendarData.to)}` : "Next two weeks"]
      : tab === "inbox"
        ? ["Inbox", `${inboxCount} to review`]
        : tab === "settings"
          ? ["Connection", conn.hub_url ?? "Not connected"]
          : proj
            ? [proj.name, `${projectData?.tasks.length ?? 0} tasks${proj.account ? ` · ${proj.account}` : ""}`]
            : ["Projects", `${projectsData?.projects.length ?? 0} projects`];
  const body =
    tab === "today"
      ? html`<${Today} data=${todayData} ctx=${ctx} inbox=${inboxCount} />`
      : tab === "calendar"
        ? html`<${Calendar} data=${calendarData} ctx=${ctx} />`
      : tab === "inbox"
        ? html`<${Inbox} data=${inboxData} waiting=${waiting} ctx=${ctx} onAccept=${accept} onDismiss=${dismiss} />`
        : tab === "settings"
          ? html`<${Settings} conn=${conn} info=${info} onRefresh=${refresh} />`
          : project
            ? html`<${Project} data=${projectData} ctx=${ctx} />`
            : html`<${Projects} data=${projectsData} ctx=${ctx} />`;

  const status = statusLine(conn);
  const banner =
    tab === "settings"
      ? null
      : !conn.configured
        ? html`<div class="banner"><b>Not connected.</b><span>Pair this device with your hub to see your tasks.</span><button class="link" onClick=${() => ctx.go("settings")}>Connect</button></div>`
        : conn.reachable === false
          ? html`<div class="banner"><b>Offline.</b><span>${status.detail}. Changes are kept and sent when the hub is back.</span></div>`
          : null;
  const toastEl = toast && html`<div class=${`toast${toast.bad ? " bad" : ""}`} role="status">${toast.text}</div>`;
  const sheetEl = sheet && html`<${QuickAdd} offline=${conn.reachable === false} onClose=${() => setSheet(false)}
    onAdded=${(/** @type {boolean} */ off) => {
      show(off ? "Saved on this device; it goes to the hub when it is back." : "Added. The hub is guessing the fields.");
      ctx.go("inbox");
    }} />`;
  const meetingSheetEl = meetingSheet && html`<${NewMeeting} calendars=${calendarData?.calendars ?? []} ctx=${ctx}
    offline=${conn.reachable === false} onClose=${() => setMeetingSheet(false)}
    onAdded=${(/** @type {boolean} */ off) => show(off ? "Saved on this device; it goes to the hub when it is back." : "Entry added.")} />`;
  const newThing = () => (tab === "calendar" ? setMeetingSheet(true) : setSheet(true));

  if (wide) {
    /** @param {Tab} t @param {string} label @param {number|null} [n] @param {boolean} [hot] */
    const navItem = (t, label, n, hot) => html`
      <button class="nav" aria-current=${tab === t && !(t === "projects" && project)} onClick=${() => ctx.go(t)}>
        ${ICON[t]}${label}${n ? html`<span class=${`n${hot ? " hot" : ""}`}>${n}</span>` : null}
      </button>`;
    const todayN = (/** @type {TodayView|null} */ (todayData)?.tasks ?? []).filter((t) => t.due && t.due <= today && t.status !== "done" && t.status !== "cancelled").length;
    return html`
      <div class="app wide">
        <aside class="side">
          ${navItem("today", "Today", todayN)}
          ${navItem("calendar", "Calendar")}
          ${navItem("inbox", "Inbox", inboxCount, true)}
          ${navItem("projects", "Projects")}
          ${projectsData?.projects.length ? html`<div class="label">Projects</div>` : null}
          <div class="plist">
            ${projectsData?.projects.map(
              (p) => html`<button class="nav" key=${p.id} aria-current=${tab === "projects" && project === p.id} onClick=${() => ctx.openProject(p.id)}>
                <${Dot} id=${p.id} />${p.name}<span class="n">${projectsData.counts.find((c) => c.project === p.id)?.open || ""}</span>
              </button>`,
            )}
          </div>
          <button class=${`conn ${status.cls}`} onClick=${() => ctx.go("settings")} aria-current=${tab === "settings"}>
            <b><span class=${`sdot ${status.cls}`}></span>${status.title}</b><span>${status.detail}</span>
          </button>
        </aside>
        <main class="main">
          <header class="mhead">
            <div class="grow">
              ${project && tab === "projects" && html`<button class="back" onClick=${back}>‹ Projects</button>`}
              <h2>${title}</h2><span class="sub">${sub}</span>
            </div>
            ${tab !== "settings" && html`<button class="btn icon" onClick=${refresh} title="Refresh (⌘R)" aria-label="Refresh">↻</button>`}
            <button class="btn" onClick=${newThing}>${tab === "calendar" ? "New entry" : "New task"} <span class="hint">⌘N</span></button>
          </header>
          ${banner}
          <div class="scroll">${body}</div>
        </main>
        <aside class="detail">
          ${pane ?? html`<div class="empty"><b>Nothing selected</b><span>Pick a task or a suggestion to see and edit it here.</span></div>`}
        </aside>
        ${toastEl}${sheetEl}${meetingSheetEl}
      </div>`;
  }

  /** @param {Tab} t @param {string} label @param {number} [badge] */
  const tabBtn = (t, label, badge) => html`
    <button class="tab" aria-current=${tab === t} onClick=${() => ctx.go(t)}>${ICON[t]}${label}${badge ? html`<span class="badge">${badge}</span>` : null}</button>`;
  return html`
    <div class="app narrow">
      ${pane
        ? html`<header class="phead"><div class="bar"><button class="back" onClick=${back}>${ICON.back}${proj && tab === "projects" ? proj.name : title}</button></div></header>
            <div class="detailp">${pane}</div>`
        : html`<header class="phead">
              <div class="bar">
                ${project && tab === "projects" ? html`<button class="back" onClick=${back}>${ICON.back}Projects</button>` : html`<span></span>`}
                ${tab !== "settings" && html`<button class="btn icon" onClick=${refresh} aria-label="Refresh">↻</button>`}
              </div>
              <h2>${title}</h2><span class="sub">${sub}</span>
            </header>
            ${banner}
            <div class="scroll">${body}</div>`}
      ${!pane && tab !== "settings" && html`<button class="fab" onClick=${newThing} aria-label=${tab === "calendar" ? "New entry" : "New task"}>${ICON.add}</button>`}
      <nav class="tabbar">
        ${tabBtn("today", "Today")}${tabBtn("calendar", "Calendar")}${tabBtn("inbox", "Inbox", inboxCount)}${tabBtn("projects", "Projects")}${tabBtn("settings", "Connection")}
      </nav>
      ${toastEl}${sheetEl}${meetingSheetEl}
    </div>`;
}

const root = document.getElementById("app");
if (root) render(html`<${App} />`, root);
