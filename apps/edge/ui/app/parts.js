// @ts-check
// Pieces every screen uses: icons, a project's mark, avatars, priority
// bars, the status box, the pending marks, the task row (with a parent
// task's subtasks folded under it) and the list section headings, and the
// context object (Ctx) the screens get from main.js.

import { html } from "../vendor/preact-htm.js";
import { dueLabel, initials, isOpen, PRIORITY, STATUS } from "./format.js";
import { dueCls } from "./model.js";
import { BlockTags } from "./blockers.js";
import { isParent, isReady, Minibar, progressOf, sizeName, StatusIcon } from "./sizes.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").Mark} Mark
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("./model.js").Model} Model
 * @typedef {import("./model.js").Scope} Scope
 * @typedef {"today"|"inbox"|"tasks"|"calendar"|"review"|"project"|"projects"|"settings"} Screen
 * @typedef {{ kind: "task", ref: string } | { kind: "suggestion", id: string } | { kind: "meeting", ref: string }} Selected
 * @typedef {{ was: import("../types/views").TaskStatus, option?: string|null, task: TaskItem, day: string }} Kept
 * @typedef {{ kind: string, at: HTMLElement|{ x: number, y: number }, ref?: string, [k: string]: unknown }} MenuReq
 * @typedef {{
 *   m: Model,
 *   tier: "wide"|"mid"|"narrow",
 *   screen: Screen,
 *   sel: Selected|null,
 *   select: (s: Selected|null) => void,
 *   follow: (ref: string) => void,
 *   back: (() => void)|null,
 *   trail: string[],
 *   openProject: (id: string) => void,
 *   go: (screen: Screen) => void,
 *   mark: (target: string) => Mark|undefined,
 *   menu: (req: MenuReq) => void,
 *   change: (t: TaskItem, change: UpdateTaskRequest, msg: string, inverse?: UpdateTaskRequest|null) => void,
 *   tick: (t: TaskItem, back?: boolean) => void,
 *   unfolded: Set<string>,
 *   fold: (ref: string, open?: boolean) => void,
 *   create: (req: import("../types/views").CreateTaskRequest, o?: { fresh?: boolean, msg?: string }) => Promise<string|null>,
 *   makeSubtasks: (t: TaskItem, items: { title: string, done: boolean }[], body: { markdown: string, version: string, was: string }) => void,
 *   finish: (t: TaskItem) => void,
 *   start: (t: TaskItem) => void,
 *   remove: (t: TaskItem) => void,
 *   move: (t: TaskItem, project: string) => void,
 *   drag: string|null,
 *   setDrag: (ref: string|null) => void,
 *   updateMeeting: (m: MeetingItem, change: UpdateMeetingRequest, msg: string) => void,
 *   deleteMeeting: (m: MeetingItem) => void,
 *   archive: (project: string, archived: boolean, msg: string) => void,
 *   newTask: (preset?: import("./newtask.js").Preset) => void,
 *   newMeeting: (day?: string) => void,
 *   handoff: ((t: TaskItem) => void)|null,
 *   toast: (text: string, bad?: boolean) => void,
 *   act: (msg: string, undo: (() => void)|null, opts?: { open?: string, write?: string }) => void,
 *   open: (url: string) => void,
 *   kept: Map<string, Kept>,
 *   cur: (t: TaskItem) => import("../types/views").TaskStatus,
 *   relevant: Set<string>,
 *   ui: Record<string, any>,
 *   setUi: (key: string, value: unknown) => void,
 *   collapsed: Set<string>,
 *   expanded: Set<string>,
 *   toggle: (id: string) => void,
 *   expand: (id: string) => void,
 *   prefs: Prefs,
 *   savePrefs: (p: Prefs, msg: string, undo?: boolean) => void,
 *   fresh: string[],
 *   offline: boolean,
 *   lists: Record<string, ListState>,
 *   setList: (key: string, patch: Partial<ListState>) => void,
 *   setFocus: (kind: "all"|"account"|"group"|"project", id?: string, only?: boolean) => void,
 *   closeMenu: () => void,
 * }} Ctx
 * @typedef {{ who: Set<string>, s: Set<string>, p: Set<string>, due: Set<string>, q: string, d14: boolean,
 *   group: string, sort: string, mode: "list"|"board", scope: Scope }} ListState
 */

/** @param {string} d @param {string} [cls] */
const svg = (d, cls = "") =>
  html`<svg class=${cls} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" dangerouslySetInnerHTML=${{ __html: d }}></svg>`;

const PATHS = {
  today: '<circle cx="12" cy="12" r="4"/><path d="M12 3v2.5M12 18.5V21M3 12h2.5M18.5 12H21M5.6 5.6l1.8 1.8M16.6 16.6l1.8 1.8M5.6 18.4l1.8-1.8M16.6 7.4l1.8-1.8"/>',
  inbox: '<path d="M4 13.5 6.5 5h11l2.5 8.5V19H4z"/><path d="M4 13.5h4.5l1.2 2.2h4.6l1.2-2.2H20"/>',
  tasks: '<path d="M4 6.5l1.6 1.6L8.5 5M4 12.5l1.6 1.6 2.9-3.1M4 18.5l1.6 1.6 2.9-3.1M12 7h8M12 13h8M12 19h8"/>',
  calendar: '<rect x="3.5" y="5" width="17" height="15" rx="2.5"/><path d="M3.5 9.5h17M8 3v4M16 3v4"/>',
  review: '<path d="M5 21V4M5 4.5h11l-2 4 2 4H5"/>',
  projects: '<path d="M3.5 7.5V18a1.5 1.5 0 0 0 1.5 1.5h14a1.5 1.5 0 0 0 1.5-1.5V9A1.5 1.5 0 0 0 19 7.5h-7L10 5H5a1.5 1.5 0 0 0-1.5 1.5z"/>',
  search: '<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  x: '<path d="M6 6l12 12M18 6L6 18"/>',
  ext: '<path d="M14 5h5v5M19 5l-8 8M11 6H6.5A1.5 1.5 0 0 0 5 7.5v10A1.5 1.5 0 0 0 6.5 19h10a1.5 1.5 0 0 0 1.5-1.5V13"/>',
  down: '<path d="M6 9l6 6 6-6" stroke-width="2.2"/>',
  right: '<path d="M9 6l6 6-6 6" stroke-width="2.4"/>',
  left: '<path d="M15 6l-6 6 6 6" stroke-width="2.2"/>',
  list: '<path d="M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01"/>',
  board: '<rect x="4" y="4" width="6" height="16" rx="1.5"/><rect x="14" y="4" width="6" height="10" rx="1.5"/>',
  dense: '<path d="M4 6h16M4 10h16M4 14h16M4 18h16"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7.5" stroke-width="2.4"/>',
  warn: '<path d="M12 4l9 15.5H3z"/><path d="M12 10v4.5M12 17.2v.1"/>',
  lock: '<rect x="5" y="11" width="14" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
  capture: '<path d="M5 4h4M5 20h4M7 4v16M13 8h6M13 12h6M13 16h4"/>',
  meeting: '<circle cx="9" cy="9" r="3"/><path d="M3.5 19a5.5 5.5 0 0 1 11 0M16 6.5a3 3 0 0 1 0 5.5M17.5 14.5A5 5 0 0 1 20.5 19"/>',
  agent: '<path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8zM18.5 16l.7 1.8 1.8.7-1.8.7-.7 1.8-.7-1.8-1.8-.7 1.8-.7z"/>',
  back: '<path d="M15 5l-7 7 7 7" stroke-width="2.2"/>',
  play: '<path d="M8 5.5v13l10.5-6.5z"/>',
  person: '<circle cx="12" cy="8.5" r="3.5"/><path d="M5 19.5a7 7 0 0 1 14 0"/>',
  settings: '<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>',
  filter: '<path d="M4 6h16M7 12h10M10 18h4"/>',
  dots: '<circle cx="5" cy="12" r="1.4" fill="currentColor"/><circle cx="12" cy="12" r="1.4" fill="currentColor"/><circle cx="19" cy="12" r="1.4" fill="currentColor"/>',
  pen: '<path d="M4 20l1-4.5L16.5 4 20 7.5 8.5 19z"/>',
  refresh: '<path d="M20 11a8 8 0 0 0-14.5-4.5L4 8M4 4v4h4M4 13a8 8 0 0 0 14.5 4.5L20 16M20 20v-4h-4"/>',
  clock: '<circle cx="12" cy="12" r="8"/><path d="M12 7.5V12l3 2"/>',
  hand: '<path d="M5 12h11M12 7l5 5-5 5M20 5v14"/>',
  mail: '<rect x="3.5" y="5.5" width="17" height="13" rx="2"/><path d="M4 7l8 6 8-6"/>',
  grip: '<circle cx="9" cy="6" r="1.3" fill="currentColor"/><circle cx="15" cy="6" r="1.3" fill="currentColor"/><circle cx="9" cy="12" r="1.3" fill="currentColor"/><circle cx="15" cy="12" r="1.3" fill="currentColor"/><circle cx="9" cy="18" r="1.3" fill="currentColor"/><circle cx="15" cy="18" r="1.3" fill="currentColor"/>',
  split: '<path d="M6 4v6a4 4 0 0 0 4 4h8M14 10l4 4-4 4M6 4v16"/>',
  out: '<path d="M10 6H6a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-4M14 4h6v6M20 4l-9 9"/>',
  todos: '<path d="M4 6.5l1.6 1.6L8.5 5M4 13l1.6 1.6 2.9-3.1M12 7h8M12 13.5h8M4 19h16"/>',
  block: '<circle cx="12" cy="12" r="8"/><path d="M6.4 17.6L17.6 6.4"/>',
  fwd: '<path d="M4 12h15M14 7l5 5-5 5"/>',
  parent: '<path d="M8 4v8a4 4 0 0 0 4 4h8M16 12l4 4-4 4"/>',
  note: '<path d="M4 5h16v10.5H10L6 19v-3.5H4z"/>',
  unlock: '<rect x="4.5" y="11" width="15" height="9" rx="2"/><path d="M8 11V8a4 4 0 0 1 7.7-1.5"/>',
};

/** @type {Record<keyof typeof PATHS, import("../vendor/preact-htm.js").VNode>} */
export const ICON = /** @type {any} */ (Object.fromEntries(Object.entries(PATHS).map(([k, d]) => [k, svg(d)])));

/** The icons a project can take in Settings. */
export const PROJECT_ICONS = {
  home: '<path d="M4 11l8-7 8 7v8.5h-6V14h-4v5.5H4z"/>',
  briefcase: '<rect x="3.5" y="7.5" width="17" height="12" rx="2"/><path d="M9 7.5V5.5h6v2M3.5 13h17"/>',
  wallet: '<rect x="3.5" y="6.5" width="17" height="12" rx="2"/><path d="M15.5 12.5h5M3.5 10h13"/>',
  spark: '<path d="M12 3.5l2 6.5 6.5 2-6.5 2-2 6.5-2-6.5-6.5-2 6.5-2z"/>',
  arch: '<path d="M5 20V11a7 7 0 0 1 14 0v9M9.5 20v-8.5a2.5 2.5 0 0 1 5 0V20M3.5 20h17"/>',
  bowl: '<path d="M4 12h16a8 8 0 0 1-16 0zM9 4.5c0 1.5 1.5 1.5 1.5 3M13.5 4.5c0 1.5 1.5 1.5 1.5 3"/>',
  headset: '<rect x="3.5" y="8" width="17" height="9" rx="3"/><path d="M9.5 17l1.2-2h2.6l1.2 2M7.5 8V6.5h9V8"/>',
  music: '<path d="M9 18V6l10-2v12"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="16.5" cy="16" r="2.5"/>',
  flask: '<path d="M9.5 3.5h5M10.5 3.5v6L5 19.5h14L13.5 9.5v-6"/>',
  code: '<path d="M8.5 7l-5 5 5 5M15.5 7l5 5-5 5"/>',
  book: '<path d="M5 4.5h11a2.5 2.5 0 0 1 2.5 2.5v12.5h-11A2.5 2.5 0 0 1 5 17zM5 17a2.5 2.5 0 0 1 2.5-2.5h11"/>',
  heart: '<path d="M12 19.5s-7.5-4.6-7.5-10a4.2 4.2 0 0 1 7.5-2.6 4.2 4.2 0 0 1 7.5 2.6c0 5.4-7.5 10-7.5 10z"/>',
  globe: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c3 3 3 14 0 17M12 3.5c-3 3-3 14 0 17"/>',
  leaf: '<path d="M5 19c0-9 5-14 14-14 0 9-5 14-14 14zM5 19l8-8"/>',
  star: '<path d="M12 4l2.4 5.2 5.6.6-4.2 3.8 1.2 5.6L12 16.4 7 19.2l1.2-5.6L4 9.8l5.6-.6z"/>',
  folder: PATHS.projects,
  pen: PATHS.pen,
};

/** A project's colour as a CSS value. @param {Model} m @param {string|null|undefined} id */
export const pcolor = (m, id) => (id ? `var(--p${m.project(id).color})` : "var(--pcal)");

/** A project's mark: its icon in its colour, or a colour square. @param {{ m: Model, id: string|null|undefined }} p */
export function PMark({ m, id }) {
  const P = m.project(id);
  const icon = P.icon && /** @type {Record<string, string>} */ (PROJECT_ICONS)[P.icon];
  return icon
    ? html`<span class="pic" style=${`--c:var(--p${P.color})`}>${svg(icon)}</span>`
    : html`<span class="sq" style=${`--c:${id ? `var(--p${P.color})` : "var(--pcal)"}`}></span>`;
}

/** @param {{ ids: string[], m: Model, lg?: boolean }} p */
export const Avatars = ({ ids, m, lg }) =>
  ids.length
    ? html`<span class=${`av${lg ? " lg" : ""}`}>${ids.slice(0, 3).map(
        (id) => html`<i key=${id} class=${id === m.me ? "me" : ""} title=${m.person(id)}>${initials(m.person(id))}</i>`,
      )}${ids.length > 3 ? html`<i>+${ids.length - 3}</i>` : null}</span>`
    : null;

/** @param {{ p: string|null|undefined }} props */
export const PriBars = ({ p }) =>
  html`<span class=${`pri ${p ?? ""}`} title=${PRIORITY[/** @type {keyof typeof PRIORITY} */ (p || "none")]}><b></b><b></b><b></b></span>`;

/** The status box; a button when `onClick` is given. @param {{ s: string, sm?: boolean, onClick?: (e: Event) => void, disabled?: boolean, label?: string }} p */
export const StatusBox = ({ s, sm, onClick, disabled, label }) =>
  onClick
    ? html`<button class=${`st ${s}${sm ? " sm" : ""}`} onClick=${onClick} disabled=${disabled} aria-label=${label} title=${label}></button>`
    : html`<span class=${`st ${s}${sm ? " sm" : ""}`}></span>`;

/** The "Saving" / "Waiting" mark of a pending write. @param {{ mark: Mark|undefined }} p */
export function PendingTag({ mark }) {
  if (!mark) return null;
  if (mark.state === "waiting") return html`<span class="saving waiting" title="Kept on this device; sent when the hub is back">◷ Waiting</span>`;
  return html`<span class="saving" title=${mark.state === "saving" ? "The hub is writing it to Notion" : "Sending"}><i></i>Saving</span>`;
}

/**
 * The status one click on the box moves a task to: To do → In progress →
 * Done, and Shift steps back. Done reopens as In progress; null: no step.
 * @param {string|null|undefined} s @param {boolean} [back]
 * @returns {import("../types/views").TaskStatus|null}
 */
export function stepOf(s, back = false) {
  const st = s ?? "todo";
  if (back) return st === "done" ? "in_progress" : st === "todo" ? null : "todo";
  return st === "todo" || st === "blocked" || st === "done" ? "in_progress" : st === "in_progress" ? "done" : "todo";
}

/** What that step says, for the box's title. @param {string|null|undefined} s @param {boolean} [back] */
export function stepLabel(s, back = false) {
  const to = stepOf(s, back);
  if (!to) return "Already to do";
  if (to === "done") return "Mark done";
  if (to === "in_progress") return isOpen(/** @type {any} */ (s ?? "todo")) ? "Start" : "Reopen, in progress";
  return isOpen(/** @type {any} */ (s ?? "todo")) ? "Back to to do" : "Reopen";
}

/** The drag type of a task, for the sidebar's projects and the board. */
export const DRAG = "text/x-atrium-task";

/** A task row or card that drags (onto a project, or a board column). @param {Ctx} ctx @param {TaskItem} t */
export function dragTask(ctx, t) {
  if (ctx.tier === "narrow" || !t.writable || t.ref.startsWith("new:")) return {};
  return {
    draggable: true,
    onDragStart: (/** @type {DragEvent} */ e) => {
      e.dataTransfer?.setData(DRAG, t.ref);
      if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
      // After the drag image is taken: the sidebar greys what cannot take it.
      setTimeout(() => ctx.setDrag(t.ref));
    },
    onDragEnd: () => ctx.setDrag(null),
  };
}

/**
 * A project that takes a dragged task: the class says whether it can
 * (`drop-no` greys it, with the reason as its title).
 * @param {Ctx} ctx @param {string} pid
 * @returns {{ cls: string, why: string|null, on: Record<string, (e: DragEvent) => void> }}
 */
export function dropOn(ctx, pid) {
  const t = ctx.drag ? ctx.m.task(ctx.drag) : undefined;
  if (!t) return { cls: "", why: null, on: {} };
  const why = ctx.m.whyNotMove(t, pid);
  const here = t.project === pid;
  const el = (/** @type {DragEvent} */ e) => /** @type {HTMLElement} */ (e.currentTarget);
  return {
    cls: here ? " drop-here" : why ? " drop-no" : " drop-ok",
    why,
    on: why
      ? {}
      : {
          onDragOver: (e) => {
            if (!e.dataTransfer?.types.includes(DRAG)) return;
            e.preventDefault();
            if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
            el(e).classList.add("over");
          },
          onDragLeave: (e) => {
            if (!el(e).contains(/** @type {Node} */ (e.relatedTarget))) el(e).classList.remove("over");
          },
          onDrop: (e) => {
            e.preventDefault();
            el(e).classList.remove("over");
            ctx.setDrag(null);
            ctx.move(t, pid);
          },
        },
  };
}

/** Stops a click from reaching the row. @param {(e: Event) => void} fn */
export const own = (fn) => (/** @type {Event} */ e) => {
  e.stopPropagation();
  fn(e);
};

/** How deep subtasks nest in a list before the rest stays in the pane. */
const MAX_DEPTH = 12;

/**
 * A task another names, as a row can show it while its own copy is not in
 * the views (a done subtask, or one in an archived project): from the link
 * and its parent.
 * @param {import("../types/views").TaskLink} l @param {TaskItem} parent @returns {TaskItem}
 */
export const fromLink = (l, parent) => ({
  ref: l.ref, key: l.key, title: l.title, status: l.status, size: l.size, due: l.due, progress: l.progress,
  project: parent.project, account: parent.account, writable: parent.writable, updated_at: parent.updated_at,
  parent: { ref: parent.ref, key: parent.key, title: parent.title, status: parent.status },
});

/**
 * A task's subtasks as the views have them, in their order: each from the
 * views or else from its link, then any the views have under it that the
 * parent does not list yet (one being created).
 * @param {Model} m @param {TaskItem} t @returns {TaskItem[]}
 */
export function subtasksOf(m, t) {
  const listed = (t.subtasks ?? []).map((l) => m.task(l.ref) ?? fromLink(l, t));
  const refs = new Set(listed.map((x) => x.ref));
  return [...listed, ...m.every.filter((x) => x.parent?.ref === t.ref && !refs.has(x.ref))];
}

/** The tasks above `t`, the topmost first, as far as the views know them. @param {Model} m @param {TaskItem} t @returns {TaskItem[]} */
export function chainOf(m, t) {
  /** @type {TaskItem[]} */
  const out = [];
  let p = t.parent;
  while (p && out.length < MAX_DEPTH && !out.some((x) => x.ref === p?.ref)) {
    const full = m.task(p.ref);
    out.unshift(full ?? /** @type {TaskItem} */ ({ ...p, account: t.account, writable: false, updated_at: t.updated_at, project: t.project }));
    p = full?.parent;
  }
  return out;
}

/**
 * The tasks of a list that start a line of their own: a subtask whose
 * parent (or a task above it) is in the same list shows under it instead.
 * @param {Model} m @param {TaskItem[]} list
 */
export function rootsOf(m, list) {
  const refs = new Set(list.map((t) => t.ref));
  return list.filter((t) => !chainOf(m, t).some((a) => refs.has(a.ref)));
}

/** The parent a subtask shows beside it when it stands alone. @param {{ m: Model, t: TaskItem }} p */
function CrumbTag({ m, t }) {
  const p = t.parent;
  if (!p) return null;
  const full = m.task(p.ref) ?? p;
  return html`<span class="crumbtag" title=${`Part of ${full.title}`}><${StatusIcon} t=${full} sm />${full.title || "Untitled"}</span>`;
}

/**
 * One task. Click opens it; the icon finishes it; the date, priority and
 * people open their menus; right-click (or a long press) opens its menu.
 * A parent task folds instead: a click on the row or its icon shows its
 * open subtasks under it (→ and ← too), its title opens it, and its icon
 * marks it done once every subtask is. On a touch screen a tap on the row
 * opens any task, a parent folds with its own chevron at the end, and a
 * swipe right marks the task done, a swipe left sets its date.
 * @param {{ t: TaskItem, ctx: Ctx, noProject?: boolean, section?: string, review?: boolean, hideMe?: boolean, depth?: number }} p
 */
export function TaskRow({ t, ctx, noProject, section, review, hideMe, depth = 0 }) {
  const { m } = ctx;
  const open = isOpen(t.status);
  const sel = ctx.sel?.kind === "task" && ctx.sel.ref === t.ref;
  const placeholder = t.ref.startsWith("new:");
  const ro = !t.writable;
  const who = hideMe ? (t.assignees ?? []).filter((a) => a !== m.me) : t.assignees ?? [];
  const P = m.project(t.project);
  const cur = ctx.cur(t);
  const option = optionShown(m, t);
  const showProject = !noProject && m.focus.size !== 1 && !depth;
  const parent = isParent(t);
  const unfolded = parent && ctx.unfolded.has(t.ref);
  const { done, total } = progressOf(t);
  const ready = isReady(t);
  /** @param {string} kind */
  const menu = (kind) => own((e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref }));
  const select = () => !placeholder && ctx.select({ kind: "task", ref: t.ref });
  const pri =
    t.priority === "urgent"
      ? html`<button class="tagp urgent" onClick=${menu("t-pri")} disabled=${ro} title="Priority: urgent (P)">Urgent</button>`
      : html`<button class=${`prib${t.priority === "high" ? "" : " quiet"}`} onClick=${menu("t-pri")} disabled=${ro}
          title=${`Priority: ${PRIORITY[t.priority ?? "none"].toLowerCase()} (P)`}><${PriBars} p=${t.priority} /></button>`;
  const hov =
    !TOUCH && open && !ro && !placeholder
      ? html`<span class="rhov">
          ${review && html`<button class="ib" onClick=${own(() => ctx.act(`Still relevant: ${t.title.slice(0, 30)}`, flagOk(ctx, t.ref)))} title="Still relevant: clear the flag for now">${ICON.check}</button>`}
          ${t.status === "todo" && html`<button class="ib" onClick=${own(() => ctx.start(t))} title="Start (S)">${ICON.play}</button>`}
          ${!t.due && html`<button class="ib" onClick=${menu("t-due")} title="Set a date (D)">${ICON.calendar}</button>`}
          ${!who.length && !(t.assignees ?? []).length && P.people.length > 0 && html`<button class="ib" onClick=${menu("t-who")} title="Assign (A)">${ICON.person}</button>`}
        </span>`
      : null;
  const iconLabel = ro
    ? `${sizeName(t.size)} · read-only`
    : parent
      ? !open
        ? `${sizeName(t.size)} · ${STATUS[cur]}: ${stepLabel(t.status)} (click)`
        : ready
          ? `${sizeName(t.size)} · all subtasks done: click to mark it done`
          : `${sizeName(t.size)} · ${done} of ${total} subtasks done${TOUCH ? "" : `: click to ${unfolded ? "fold them" : "show them"}`}`
      : `${sizeName(t.size)} · ${stepLabel(t.status)} (click) · ${stepLabel(t.status, true)} (Shift-click)`;
  const stillOpen = () => ctx.toast(`${total - done} of ${total} subtasks still open: finish them first.`);
  // A parent cannot be ticked from a list while subtasks are open.
  const iconClick = (/** @type {MouseEvent} */ e) => {
    if (parent && open && !ready) TOUCH ? stillOpen() : ctx.fold(t.ref);
    else if (parent && ready) ctx.finish(t);
    else ctx.tick(t, e.shiftKey);
  };
  const next = open && t.next;
  const swipe = open && !ro && !placeholder;
  const touch = rowTouch({
    hold: () => !placeholder && ctx.menu({ kind: "ctx", at: { x: innerWidth / 2, y: innerHeight - 40 }, ref: t.ref }),
    right: swipe ? () => (parent && !ready ? stillOpen() : ctx.finish(t)) : null,
    left: swipe ? () => ctx.menu({ kind: "t-due", at: { x: innerWidth / 2, y: innerHeight / 2 }, ref: t.ref }) : null,
  });
  // Touch: one chevron at the end folds a parent, with its open subtasks' count.
  const foldB =
    TOUCH &&
    parent &&
    html`<button class=${`fold-b${unfolded ? " open" : ""}`} onClick=${own(() => ctx.fold(t.ref))} aria-expanded=${unfolded}
      aria-label=${`${unfolded ? "Hide" : "Show"} the ${total - done} open subtasks`}>${total - done || ""}${ICON.right}</button>`;
  const row = html`
    <div class=${`row${sel ? " sel" : ""}${open ? "" : " done"}${parent ? " feat" : ""}${depth ? " kid" : ""}${ctx.drag === t.ref ? " dragging" : ""}`}
      style=${`--c:${pcolor(m, t.project)};--d:${depth}`} tabindex="0"
      data-row=${`task:${t.ref}`} role="button" aria-expanded=${parent ? unfolded : undefined} ...${dragTask(ctx, t)}
      onClick=${() => (parent && !TOUCH ? ctx.fold(t.ref) : select())}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        if (e.target !== e.currentTarget || !parent) return;
        if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
          e.preventDefault();
          ctx.fold(t.ref, e.key === "ArrowRight");
        } else if (e.key === "Enter") {
          // Enter opens a parent task; a click on the row folds it.
          e.preventDefault();
          e.stopPropagation();
          select();
        }
      }}
      onContextMenu=${(/** @type {MouseEvent} */ e) => {
        e.preventDefault();
        // A long press on a touch screen is the row's own timer.
        if (placeholder || HELD.touch) return;
        ctx.menu({ kind: "ctx", at: { x: e.clientX, y: e.clientY }, ref: t.ref });
      }}
      ...${touch}>
      <${StatusIcon} t=${t} onClick=${own((e) => iconClick(/** @type {MouseEvent} */ (e)))} disabled=${ro || placeholder} label=${iconLabel} />
      <div class="rmain">
        ${parent && !TOUCH
          ? html`<div class="rtitle"><span class="tt" onClick=${own(select)} title="Open the parent task">${t.title || "Untitled"}</span>
              <button class=${`fold${unfolded ? " open" : ""}`} onClick=${own(() => ctx.fold(t.ref))} title=${`${unfolded ? "Fold" : "Show"} the subtasks (→ / ←)`}>
                ${ICON.right}${done}/${total} subtasks</button></div>`
          : html`<div class="rtitle">${t.title || "Untitled"}</div>`}
        <div class="rmeta">
          ${showProject && html`<span class="pj">${P.name}</span>`}
          ${!depth && t.parent && html`<${CrumbTag} m=${m} t=${t} />`}
          ${t.due && html`<button class=${`due ${dueCls(t, m.today)}`} onClick=${menu("t-due")} disabled=${ro} title="Change the date (D)">${dueLabel(t.due, m.today)}</button>`}
          ${cur === "blocked" && section !== "blocked" && open && !t.blocked && html`<span class="due over">Blocked</span>`}
          <${BlockTags} t=${t} ctx=${ctx} />
          ${option && html`<span>${option}</span>`}
          ${parent && total > 0 && html`<${Minibar} t=${t} />`}
          ${TOUCH && parent && html`<span class="prog">${done}/${total}</span>`}
          ${next && html`<span class="next">Next: <b>${next.title || "Untitled"}</b></span>`}
          ${ro && html`<span class="rolock" title="Read-only in Atrium">${ICON.lock}</span>`}
        </div>
      </div>
      <div class="rend">
        <${PendingTag} mark=${ctx.mark(t.ref)} />
        ${hov}
        ${who.length > 0 && html`<button class="avb" onClick=${menu("t-who")} disabled=${ro} title=${`Assigned to ${(t.assignees ?? []).map(m.first).join(", ")} (A)`}><${Avatars} ids=${who} m=${m} /></button>`}
        ${pri}
        ${(ctx.tier === "narrow" || TOUCH) && !placeholder && html`<button class="ib more-b" onClick=${menu("ctx")} aria-label="More actions">${ICON.dots}</button>`}
        ${foldB}
      </div>
    </div>`;
  if (!unfolded || depth >= MAX_DEPTH) return row;
  // Unfolded: the open subtasks, nested, and a line for the done ones.
  const kids = subtasksOf(m, t);
  const shown = kids.filter((k) => isOpen(k.status));
  const closed = kids.length - shown.length;
  return html`${row}
    ${shown.map((k) => html`<${TaskRow} key=${k.ref} t=${k} ctx=${ctx} hideMe=${hideMe} noProject=${noProject} section=${section} depth=${depth + 1} />`)}
    ${closed > 0 && html`<div class="row kid kidmore" style=${`--c:${pcolor(m, t.project)};--d:${depth + 1}`} role="button" tabindex="-1" onClick=${select}>
      ${closed} done · open the parent task to see them</div>`}`;
}

/**
 * The rows of a list: each task that starts a line, with its subtasks
 * folded under it.
 * @param {{ tasks: TaskItem[], ctx: Ctx, noProject?: boolean, section?: string, review?: boolean, hideMe?: boolean }} p
 */
export const TaskRows = ({ tasks, ctx, ...o }) => rootsOf(ctx.m, tasks).map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} ...${o} />`);

/**
 * The database's own name for an open task's status, when it says more
 * than the status box: not the plain name, and not the first to-do option
 * (`Not started`, `Backlog`).
 * @param {Model} m @param {TaskItem} t
 */
export function optionShown(m, t) {
  const o = t.status_option;
  if (!o || !isOpen(t.status)) return null;
  const s = t.status ?? "todo";
  if (o.toLowerCase() === STATUS[s].toLowerCase()) return null;
  if (s === "todo" && m.project(t.project).statuses.find((x) => x.status === "todo")?.name === o) return null;
  return o;
}

/** Clears a Review flag for this session; the Undo puts it back. @param {Ctx} ctx @param {string} ref */
export function flagOk(ctx, ref) {
  ctx.relevant.add(ref);
  return () => ctx.relevant.delete(ref);
}

/** A touch screen without hover: rows open on a tap and swipe (see TaskRow). */
export const TOUCH = typeof matchMedia === "function" && matchMedia("(hover: none) and (pointer: coarse)").matches;

/** How far a swipe goes before it acts, in px. */
const SWIPE = 72;

/**
 * Touch on a row: a long press calls `hold` (the row's menu); a swipe
 * right calls `right`, a swipe left `left`, when given. The row follows the
 * finger and says what letting go does (`data-swipe`).
 * @param {{ hold: () => void, right?: (() => void)|null, left?: (() => void)|null }} p
 */
export function rowTouch({ hold, right, left }) {
  const g = GESTURE;
  const stop = () => clearTimeout(g.timer);
  const end = () => {
    stop();
    HELD.touch = false;
    if (g.el) {
      g.el.style.removeProperty("--sx");
      delete g.el.dataset.swipe;
    }
    g.el = null;
  };
  return {
    onTouchStart: (/** @type {TouchEvent} */ e) => {
      stop();
      HELD.touch = true;
      Object.assign(g, { el: e.currentTarget, x0: e.touches[0].clientX, y0: e.touches[0].clientY, dx: 0, axis: "" });
      g.timer = setTimeout(() => {
        HELD.at = Date.now();
        hold();
      }, 520);
    },
    onTouchMove: (/** @type {TouchEvent} */ e) => {
      const mx = e.touches[0].clientX - g.x0;
      const my = e.touches[0].clientY - g.y0;
      if (!g.axis && Math.abs(mx) + Math.abs(my) > 10) {
        stop();
        g.axis = Math.abs(mx) > Math.abs(my) * 1.5 && (mx > 0 ? right : left) ? "x" : "y";
      }
      if (g.axis !== "x" || !g.el) return;
      g.dx = mx > 0 ? (right ? mx : 0) : left ? mx : 0;
      g.el.style.setProperty("--sx", `${g.dx}px`);
      g.el.dataset.swipe = g.dx >= SWIPE ? "done" : g.dx <= -SWIPE ? "date" : g.dx > 0 ? "r" : "l";
    },
    onTouchEnd: () => {
      if (g.axis === "x") {
        HELD.at = Date.now();
        if (g.dx >= SWIPE) right?.();
        else if (g.dx <= -SWIPE) left?.();
      }
      end();
    },
    onTouchCancel: end,
  };
}
/** The one touch gesture under way, kept outside the rows so a re-render does not lose it. */
const GESTURE = {
  /** @type {ReturnType<typeof setTimeout>|undefined} */
  timer: undefined,
  /** @type {HTMLElement|null} */
  el: /** @type {HTMLElement|null} */ (null),
  x0: 0,
  y0: 0,
  dx: 0,
  axis: "",
};
/**
 * When a long press or swipe last ended, so the click after it is ignored;
 * whether a finger is down on a row; and `eat`: the next click only ends a
 * press that closed a menu, so it is swallowed (main.js).
 */
export const HELD = { at: 0, touch: false, eat: false };

/**
 * A section heading: a caps label with a count and a rule, folding when
 * `id` is given.
 * @param {{ label: unknown, n: unknown, ctx?: Ctx, id?: string, closed?: boolean, bad?: boolean, add?: unknown }} p
 */
export function GroupHead({ label, n, ctx, id, closed, bad, add }) {
  const fold = id && ctx;
  return html`<div class=${`gh caps${bad ? " bad" : ""}`} role=${fold ? "button" : undefined} tabindex=${fold ? 0 : undefined}
      aria-expanded=${fold ? !closed : undefined}
      onClick=${fold ? () => ctx.toggle(/** @type {string} */ (id)) : undefined}
      onKeyDown=${fold ? (/** @type {KeyboardEvent} */ e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), ctx.toggle(/** @type {string} */ (id))) : undefined}>
    ${fold && html`<span class=${`chev${closed ? "" : " open"}`}>${ICON.right}</span>`}${label} <span class="n">${n}</span><span class="rule"></span>${add}
  </div>`;
}

/**
 * A list section of tasks: heading, then a sheet of rows (at most `lim`
 * until expanded). The count is of what is still to do.
 * @param {{ id: string, label: string, tasks: TaskItem[], ctx: Ctx, lim?: number, closed?: boolean, bad?: boolean, section?: string, hideMe?: boolean, noProject?: boolean, review?: boolean, add?: unknown }} p
 */
export function Section({ id, label, tasks: all, ctx, lim = 1e9, closed: closedByDefault, bad, section, hideMe, noProject, review, add }) {
  // A subtask shows under its parent when both are here.
  const tasks = rootsOf(ctx.m, all);
  if (!tasks.length) return null;
  const closed = ctx.collapsed.has(id) !== !!closedByDefault;
  const max = ctx.expanded.has(id) ? 1e9 : lim;
  const open = tasks.filter((t) => isOpen(t.status)).length;
  const n = closedByDefault || open === tasks.length ? String(tasks.length) : `${open} · ${tasks.length - open} done`;
  return html`<${GroupHead} label=${label} n=${n} ctx=${ctx} id=${id} closed=${closed} bad=${bad} add=${add} />
    ${!closed &&
    html`<div class="sheet">
      ${tasks.slice(0, max).map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} section=${section} hideMe=${hideMe} noProject=${noProject} review=${review} />`)}
      ${tasks.length > max && html`<button class="more" onClick=${() => ctx.expand(id)}>Show ${tasks.length - max} more</button>`}
    </div>`}`;
}

/** @param {{ children?: unknown }} p */
export const None = ({ children }) => html`<p class="none">${children}</p>`;

/**
 * A view's heading: serif title, an italic lede, tools on the right.
 * @param {{ title: string, lede?: unknown, tools?: unknown, crumb?: unknown }} p
 */
export const Head = ({ title, lede, tools, crumb }) =>
  html`<header class="vhead"><div class="grow">${crumb}<h1>${title}</h1>${lede ? html`<p class="lede">${lede}</p>` : null}</div><div class="vtools">${tools}</div></header>`;

/**
 * Mine / Others / Everyone, with counts of open tasks when given.
 * @param {{ value: Scope|"", onChange: (s: Scope) => void, counts?: Record<Scope, number> }} p
 */
export const ScopeSeg = ({ value, onChange, counts }) =>
  html`<div class="seg" role="group" aria-label="Whose tasks">
    ${/** @type {[Scope, string][]} */ ([["mine", "Mine"], ["others", "Others"], ["all", "Everyone"]]).map(
      ([v, l]) => html`<button key=${v} class=${value === v ? "on" : ""} aria-pressed=${value === v} onClick=${() => onChange(v)}>${l}${counts ? html`<em>${counts[v]}</em>` : null}</button>`,
    )}
  </div>`;

/** A loading or empty screen. @param {{ title: string, children?: unknown }} p */
export const Empty = ({ title, children }) => html`<div class="placeholder"><b>${title}</b><span>${children}</span></div>`;
