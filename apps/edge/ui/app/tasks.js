// @ts-check
// Tasks across every project, and the same list on a project's page: whose
// tasks (Mine / Others / Everyone), one Filter menu with what is active
// beside it, a title or key search, one Display menu (group, sort, rows),
// and a list or a board. A subtask shows under its parent task when both
// match, and on its own, naming its parent, when only it does.

import { html } from "../vendor/preact-htm.js";
import { daysFrom, dueLabel, isOpen, isoDate, lw, PRIORITY, STATUS, short, taskHit } from "./format.js";
import { byTodo, DUE, dueBucket, dueCls, SORT } from "./model.js";
import { Avatars, dragTask, dropOn, GroupHead, Head, ICON, None, optionShown, pcolor, PMark, PriBars, rootsOf, ScopeSeg, TaskRow } from "./parts.js";
import { BlockTags, isBlocked } from "./blockers.js";
import { isParent, isReady, Minibar, progressOf, StatusIcon } from "./sizes.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").ListState} ListState
 * @typedef {import("./model.js").Scope} Scope
 */

/** A fresh list state. @param {Partial<ListState>} [o] @returns {ListState} */
export const newList = (o = {}) => ({
  who: new Set(), s: new Set(), p: new Set(), due: new Set(), q: "", d14: false,
  group: "status", sort: "pri", mode: "list", scope: "mine", ...o,
});

/** Edited within the last `n` days. @param {TaskItem} t @param {number} n */
export const editedWithin = (t, n) => daysFrom(isoDate(new Date()), isoDate(new Date(t.updated_at))) <= n;

/**
 * The tasks a list shows, by its filters. Finished ones from the last 14
 * days (a list folds them into Done at its end), any age when searched
 * for or asked for by a status filter, and all of them with `withDone`.
 * @param {Ctx} ctx @param {ListState} L @param {TaskItem[]} base @param {boolean} [withDone]
 */
export function filtered(ctx, L, base, withDone = false) {
  const { m } = ctx;
  const q = L.q.trim().toLowerCase();
  return base.filter((t) => {
    const a = t.assignees ?? [];
    if (L.who.size) {
      const ok = (m.me && L.who.has(m.me) && m.isMine(t)) || a.some((x) => L.who.has(x)) || (L.who.has("-") && !a.length && !m.isMine(t));
      if (!ok) return false;
    } else if (!m.scopeOk(t, L.scope)) return false;
    if (L.s.size) {
      const s = ctx.cur(t);
      // Blocked takes the tasks an open task blocks, whatever their status.
      if (!L.s.has(s) && !(s === "cancelled" && L.s.has("done")) && !(L.s.has("blocked") && isBlocked(t))) return false;
    } else if (!withDone && !isOpen(t.status) && !q && !editedWithin(t, 14)) return false;
    if (L.d14 && !isOpen(t.status) && !editedWithin(t, 14)) return false;
    if (L.p.size && !L.p.has(t.priority ?? "none")) return false;
    if (L.due.size && !L.due.has(dueBucket(t, m.today))) return false;
    return !q || taskHit(t, q) > 0;
  });
}

/** Open counts for the scope buttons. @param {Ctx} ctx @param {TaskItem[]} base @returns {Record<Scope, number>} */
export function scopeCounts(ctx, base) {
  const open = base.filter((t) => isOpen(t.status));
  return { mine: open.filter(ctx.m.isMine).length, others: open.filter(ctx.m.isOthers).length, all: open.length };
}

const FNAME = /** @type {const} */ ({ who: "Person", s: "Status", p: "Priority", due: "Due" });

/**
 * One row: whose tasks, Filter with what is active beside it, how many
 * match, a title search, and Display.
 * @param {{ ctx: Ctx, list: string, base: TaskItem[], people?: boolean }} p
 */
export function Toolbar({ ctx, list: key, base, people = true }) {
  const L = ctx.lists[key];
  const narrow = ctx.tier === "narrow";
  const { m } = ctx;
  /** @param {"who"|"s"|"p"|"due"} f @param {string} v */
  const name = (f, v) =>
    f === "who" ? (v === "-" ? "Unassigned" : m.first(v)) : f === "s" ? STATUS[/** @type {TaskStatus} */ (v)] : f === "p" ? PRIORITY[/** @type {keyof typeof PRIORITY} */ (v)] : DUE[/** @type {keyof typeof DUE} */ (v)];
  const active = /** @type {("who"|"s"|"p"|"due")[]} */ (Object.keys(FNAME)).filter((f) => L[f].size);
  const shown = active.length || L.q || L.d14 ? filtered(ctx, L, base).length : null;
  const openBase = base.filter((t) => isOpen(t.status));
  return html`<div class="tb">
    ${people && html`<${ScopeSeg} value=${L.who.size ? "" : L.scope} counts=${narrow ? undefined : scopeCounts(ctx, base)}
      onChange=${(/** @type {Scope} */ s) => ctx.setList(key, { scope: s, who: new Set() })} />`}
    <button class=${`fchip${active.length ? " on" : ""}`} aria-label="Filter" title="Filter"
      onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "filter", at: /** @type {HTMLElement} */ (e.currentTarget), list: key, base: openBase })}>
      ${ICON.filter}${narrow ? "" : "Filter"}${ICON.down}</button>
    ${active.map(
      (f) => html`<span class="fact" key=${f}>${FNAME[f]}: <b>${[...L[f]].map((v) => name(f, v)).join(", ")}</b>
        <button onClick=${() => ctx.setList(key, { [f]: new Set() })} title="Remove this filter" aria-label=${`Remove the ${FNAME[f]} filter`}>${ICON.x}</button></span>`,
    )}
    ${L.d14 && html`<span class="fact"><b>Last 14 days</b><button onClick=${() => ctx.setList(key, { d14: false })} aria-label="Remove the 14-day filter">${ICON.x}</button></span>`}
    ${active.length + Number(L.d14) > 1 && html`<button class="mini" onClick=${() => ctx.setList(key, { who: new Set(), s: new Set(), p: new Set(), due: new Set(), d14: false })}>Clear all</button>`}
    ${shown !== null && html`<span class="shown">${shown} shown</span>`}
    <span class="grow"></span>
    ${!narrow &&
    html`<label class="q">${ICON.search}<input id=${`q-${key}`} placeholder="Filter by title or ID" value=${L.q}
      onInput=${(/** @type {any} */ e) => ctx.setList(key, { q: e.currentTarget.value })}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Escape" && (e.stopPropagation(), /** @type {HTMLElement} */ (e.currentTarget).blur())} /></label>`}
    <button class="fchip" aria-label="Display" title="Display"
      onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "display", at: /** @type {HTMLElement} */ (e.currentTarget), list: key })}>
      ${ICON.dense}${narrow ? "" : "Display"}${ICON.down}</button>
  </div>`;
}

/**
 * Groups of a list's open tasks.
 * @param {Ctx} ctx @param {TaskItem[]} ts @param {string} by
 * @returns {{ k: string, label: unknown, items: TaskItem[] }[]}
 */
function groupsOf(ctx, ts, by) {
  const { m } = ctx;
  const others = [...new Set(ts.flatMap((t) => t.assignees ?? []))].filter((a) => a !== m.me).sort((a, b) => m.first(a).localeCompare(m.first(b)));
  /** @type {{ order: string[], key: (t: TaskItem) => string, label: (k: string) => unknown }} */
  const def =
    by === "project"
      ? { order: [...m.live.map((p) => p.id), ""], key: (t) => (t.project && m.liveIds.has(t.project) ? t.project : ""), label: (k) => html`<${PMark} m=${m} id=${k || null} /> ${k ? m.project(k).name : "No project"}` }
      : by === "priority"
        ? { order: ["urgent", "high", "medium", "low", "none"], key: (t) => t.priority ?? "none", label: (k) => PRIORITY[/** @type {keyof typeof PRIORITY} */ (k)] }
        : by === "person"
          ? { order: [m.me ?? "", ...others, "-"], key: (t) => (m.isMine(t) ? m.me ?? "" : (t.assignees ?? [])[0] ?? "-"), label: (k) => (k === "-" ? "Unassigned" : `${m.person(k)}${k === m.me ? " (me)" : ""}`) }
          : by === "due"
            ? { order: ["overdue", "today", "week", "later", "none"], key: (t) => dueBucket(t, m.today), label: (k) => DUE[/** @type {keyof typeof DUE} */ (k)] }
            : { order: ["in_progress", "blocked", "todo"], key: (t) => (isBlocked(t) ? "blocked" : ctx.cur(t)), label: (k) => STATUS[/** @type {TaskStatus} */ (k)] };
  return def.order.map((k) => ({ k, label: def.label(k), items: ts.filter((t) => def.key(t) === k) })).filter((g) => g.items.length);
}

/** The tasks made since you came to this screen, above the list or board. @param {{ ctx: Ctx, project?: string }} p */
export function JustAdded({ ctx, project }) {
  const fresh = ctx.m.every.filter((t) => ctx.fresh.includes(t.ref) && (!project || t.project === project));
  if (!fresh.length) return null;
  return html`<${GroupHead} label="Just added" n=${fresh.length} />
    <div class="sheet" style="margin-bottom:14px">${fresh.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} noProject=${!!project} />`)}</div>`;
}

/**
 * A grouped list.
 * @param {{ ctx: Ctx, list: string, tasks: TaskItem[], project?: string }} p
 */
export function TaskList({ ctx, list: key, tasks, project }) {
  const L = ctx.lists[key];
  const hideMe = L.scope === "mine" && !L.who.size;
  // A subtask shows under its parent when both are in the list.
  const ts = rootsOf(ctx.m, tasks.filter((t) => !ctx.fresh.includes(t.ref)));
  const compact = ctx.ui.rows === "compact" && ctx.tier !== "narrow";
  if (!ts.length) return html`<${JustAdded} ctx=${ctx} project=${project} />${!ctx.fresh.length && html`<${None}>Nothing matches these filters.<//>`}`;
  const by = L.group;
  const sort = SORT[L.sort] ?? SORT.pri;
  // Finished tasks come last, in one Done group, folded unless looked for.
  const closedTs = ts.filter((t) => !isOpen(ctx.cur(t)));
  const groups = groupsOf(ctx, closedTs.length ? ts.filter((t) => !closedTs.includes(t)) : ts, by);
  if (closedTs.length) groups.push({ k: "done", label: STATUS.done, items: closedTs });
  const lookedFor = !!L.q.trim() || L.s.has("done");
  return html`<div class=${compact ? "compact" : ""}>
    <${JustAdded} ctx=${ctx} project=${project} />
    ${groups.map((g) => {
      const id = `${key}:${by}:${g.k}`;
      const closed = ctx.collapsed.has(id) !== (g.k === "done" && !lookedFor);
      const max = ctx.expanded.has(id) ? 1e9 : 25;
      // To do puts Next first and Someday last.
      const items = [...g.items].sort(g.k === "done" ? SORT.upd : by === "status" && g.k === "todo" ? byTodo(sort) : sort);
      /** @type {import("./newtask.js").Preset|null} */
      const preset =
        g.k === "done" ? null
        : by === "status" ? { status: /** @type {TaskStatus} */ (g.k), project }
        : by === "project" ? (g.k ? { project: g.k } : null)
        : by === "person" ? { who: g.k, project }
        : by === "priority" && g.k !== "none" ? { priority: /** @type {any} */ (g.k), project }
        : null;
      const add = preset && html`<button class="ghadd" onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); ctx.newTask(preset); }} title="Add a task here" aria-label="Add a task here">+</button>`;
      // Grouped by project, a group takes a task dragged from another one.
      const drop = by === "project" && g.k ? dropOn(ctx, g.k) : null;
      return html`<div key=${id} class=${drop ? `pgroup${drop.cls}` : undefined} title=${drop?.why ?? undefined} ...${drop?.on ?? {}}>
        <${GroupHead} label=${g.label} n=${items.length} ctx=${ctx} id=${id} closed=${closed} bad=${g.k === "overdue" || g.k === "blocked"} add=${add} />
        ${!closed &&
        html`<div class="sheet">
          ${items.slice(0, max).map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} noProject=${!!project || by === "project"} section=${by === "status" ? g.k : undefined} hideMe=${hideMe} />`)}
          ${items.length > max && html`<button class="more" onClick=${() => ctx.expand(id)}>Show ${items.length - max} more</button>`}
        </div>`}
      </div>`;
    })}
  </div>`;
}

/** @type {[TaskStatus, string][]} */
const COLUMNS = [["todo", "To do"], ["in_progress", "In progress"], ["blocked", "Blocked"], ["done", "Done, last 14 days"]];

/**
 * The board: a column per status; drag a card to change its status.
 * @param {{ ctx: Ctx, list: string, tasks: TaskItem[], project?: string }} p
 */
export function Board({ ctx, list: key, tasks, project }) {
  const L = ctx.lists[key];
  const { m } = ctx;
  const hideMe = L.scope === "mine" && !L.who.size;
  const sort = SORT[L.sort] ?? SORT.pri;
  // A parent task is one card; its subtasks move inside it.
  const ts = rootsOf(m, tasks.filter((t) => !ctx.fresh.includes(t.ref) && (isOpen(t.status) || editedWithin(t, 14))));
  /** @param {TaskStatus} s */
  const drop = (s) => ({
    onDragOver: (/** @type {DragEvent} */ e) => {
      if (!e.dataTransfer?.types.includes("text/x-atrium-task")) return;
      e.preventDefault();
      /** @type {HTMLElement} */ (e.currentTarget).classList.add("over");
    },
    onDragLeave: (/** @type {DragEvent} */ e) => {
      if (!(/** @type {HTMLElement} */ (e.currentTarget).contains(/** @type {Node} */ (e.relatedTarget)))) /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over");
    },
    onDrop: (/** @type {DragEvent} */ e) => {
      /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over");
      const t = m.task(e.dataTransfer?.getData("text/x-atrium-task") ?? "");
      if (!t || t.status === s || (s === "done" && t.status === "cancelled")) return;
      e.preventDefault();
      ctx.setDrag(null);
      if (s === "done") ctx.finish(t);
      else ctx.change(t, { status: s }, `Moved to ${STATUS[s].toLowerCase()}: ${short(t.title, 28)}`);
    },
  });
  return html`<${JustAdded} ctx=${ctx} project=${project} />
    <div class="board">
      ${COLUMNS.map(([s, label]) => {
        const items = ts.filter((t) => t.status === s || (s === "done" && t.status === "cancelled")).sort(s === "done" ? SORT.upd : s === "todo" ? byTodo(sort) : sort);
        const id = `${key}:board:${s}`;
        const max = ctx.expanded.has(id) ? 1e9 : 12;
        return html`<div class="bcol" key=${s} ...${drop(s)}>
          <div class="caps">${label} <span class="n">${items.length}</span></div>
          ${items.slice(0, max).map((t) => {
            const sel = ctx.sel?.kind === "task" && ctx.sel.ref === t.ref;
            const who = hideMe ? (t.assignees ?? []).filter((a) => a !== m.me) : t.assignees ?? [];
            const parent = isParent(t);
            const { done, total } = progressOf(t);
            const open = isOpen(t.status);
            // A parent's icon opens it, or finishes it once every subtask is done.
            const icon = (/** @type {MouseEvent} */ e) => {
              e.stopPropagation();
              if (parent && isReady(t)) ctx.finish(t);
              else if (parent && open) ctx.select({ kind: "task", ref: t.ref });
              else ctx.tick(t, e.shiftKey);
            };
            return html`<div key=${t.ref} class=${`card${sel ? " sel" : ""}${open ? "" : " done"}${parent ? " feat" : ""}${ctx.drag === t.ref ? " dragging" : ""}`} style=${`--c:${pcolor(m, t.project)}`}
                tabindex="0" data-row=${`task:${t.ref}`} ...${dragTask(ctx, t)}
                onClick=${() => ctx.select({ kind: "task", ref: t.ref })}
                onContextMenu=${(/** @type {MouseEvent} */ e) => { e.preventDefault(); ctx.menu({ kind: "ctx", at: { x: e.clientX, y: e.clientY }, ref: t.ref }); }}>
              <div class="ct"><${StatusIcon} t=${t} sm onClick=${icon} disabled=${!t.writable} /><span>${t.title || "Untitled"}</span></div>
              ${parent && total > 0 && html`<div class="cprog"><${Minibar} t=${t} />${done}/${total}</div>`}
              ${parent && open && t.next && html`<div class="cf"><span class="next">Next: ${t.next.title || "Untitled"}</span></div>`}
              ${t.blocked && open && html`<div class="cf rmeta"><${BlockTags} t=${t} ctx=${ctx} /></div>`}
              <div class="cf">
                ${!project && m.focus.size !== 1 && html`<span class="pj">${m.project(t.project).name}</span>`}
                ${t.due && html`<span class=${`due ${dueCls(t, m.today)}`}>${dueLabel(t.due, m.today)}</span>`}
                ${optionShown(m, t) && html`<span>${optionShown(m, t)}</span>`}
                <span class="grow"></span>
                ${t.priority === "urgent" ? html`<span class="tagp urgent">Urgent</span>` : t.priority === "high" ? html`<${PriBars} p="high" />` : null}
                <${Avatars} ids=${who} m=${m} />
              </div>
            </div>`;
          })}
          ${items.length > max && html`<button class="more" onClick=${() => ctx.expand(id)}>Show ${items.length - max} more</button>`}
        </div>`;
      })}
    </div>
    <p class="none" style="margin-top:10px">Columns are Atrium's own statuses; a card keeps its database's name for its status. Drag a card to change it, or onto a project in the sidebar to move it there.</p>`;
}

/** List or board, by the list's mode (the phone always lists). @param {{ ctx: Ctx, list: string, base: TaskItem[], project?: string }} p */
export function ListOrBoard({ ctx, list: key, base, project }) {
  const L = ctx.lists[key];
  if (L.mode === "board" && ctx.tier !== "narrow") return html`<${Board} ctx=${ctx} list=${key} key="b" tasks=${filtered(ctx, L, base, true)} project=${project} />`;
  return html`<${TaskList} ctx=${ctx} list=${key} key="l" tasks=${filtered(ctx, L, base)} project=${project} />`;
}

/** List / Board. @param {{ ctx: Ctx, list: string }} p */
export const ModeSeg = ({ ctx, list: key }) =>
  ctx.tier === "narrow"
    ? null
    : html`<div class="seg">
        <button class=${ctx.lists[key].mode === "list" ? "on" : ""} aria-pressed=${ctx.lists[key].mode === "list"} onClick=${() => ctx.setList(key, { mode: "list" })}>${ICON.list}List</button>
        <button class=${ctx.lists[key].mode === "board" ? "on" : ""} aria-pressed=${ctx.lists[key].mode === "board"} onClick=${() => ctx.setList(key, { mode: "board" })}>${ICON.board}Board</button>
      </div>`;

/** The Tasks screen. @param {{ ctx: Ctx, loaded: boolean, truncated: boolean }} p */
export function Tasks({ ctx, loaded, truncated }) {
  const { m } = ctx;
  const open = m.shown.filter((t) => isOpen(t.status));
  const mine = open.filter(m.isMine);
  const lede = loaded ? `${mine.length} of ${open.length} open tasks are yours, across ${lw(new Set(mine.map((t) => t.project)).size)} projects.` : "Reading the tasks…";
  return html`<${Head} title="Tasks" lede=${lede} tools=${html`<${ModeSeg} ctx=${ctx} list="tasks" />`} />
    <div class="vbody" data-sc="tasks">
      <${Toolbar} ctx=${ctx} list="tasks" base=${m.shown} />
      <${ListOrBoard} ctx=${ctx} list="tasks" base=${m.shown} />
      ${truncated && html`<p class="note">Some open tasks could not be read: the hub lists at most 200 at a time, and a project or tasks without one went over.</p>`}
    </div>`;
}
