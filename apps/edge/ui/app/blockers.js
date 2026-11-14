// @ts-check
// Task dependencies (ADR 0028, 0032): the tasks a task waits for and the
// ones it holds up. A task is blocked while its status says so or a task
// it is blocked by is still open (the hub's `blocked`); finishing that
// task frees it. Rows say what they wait for, and the pane shows what a
// task waits for, what it holds up and when it can start. Notion keeps
// them as the database's own `Blocked by` / `Blocking` relation, so they
// stay in one database.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { dueClass, dueLabel, isOpen, short, STATUS } from "./format.js";
import { StatusIcon } from "./sizes.js";
import { Avatars, ICON } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskLink} TaskLink
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./model.js").Model} Model
 */

/** An open task that cannot go ahead: by its status, or by an open blocker. @param {TaskItem} t */
export const isBlocked = (t) => isOpen(t.status) && (t.status === "blocked" || !!t.blocked);

/** A link as this device knows it now: the cached task wins. @param {Model} m @param {TaskLink} l */
const live = (m, l) => m.task(l.ref) ?? l;

/** The links whose task is still open. @param {Model} m @param {TaskLink[]|undefined} links */
export const openLinks = (m, links) => (links ?? []).filter((l) => isOpen(live(m, l).status ?? "todo"));

/** The refs a task is blocked by, for a write that replaces them. @param {TaskItem} t */
const refsOf = (t) => (t.blocked_by ?? []).map((l) => l.ref);

/**
 * The tasks `t` holds up, as far as the views know them: every task that
 * cannot be a blocker of `t` without a loop.
 * @param {Model} m @param {TaskItem} t
 */
export function downstream(m, t) {
  const out = new Set([t.ref]);
  /** @param {TaskItem} x @param {number} d */
  const walk = (x, d) => {
    for (const l of x.blocking ?? []) {
      if (out.has(l.ref) || d > 30) continue;
      out.add(l.ref);
      const k = m.task(l.ref);
      if (k) walk(k, d + 1);
    }
  };
  walk(t, 0);
  return out;
}

/** Makes `t` blocked by `x` too. @param {Ctx} ctx @param {TaskItem} t @param {{ ref: string, title: string }} x */
export function addBlocker(ctx, t, x) {
  const was = refsOf(t);
  ctx.change(t, { blocked_by: [...was, x.ref] }, `Blocked by ${short(x.title, 30)}`, { blocked_by: was });
}

/** Stops `t` being blocked by `ref`. @param {Ctx} ctx @param {TaskItem} t @param {string} ref @param {string} title */
export function dropBlocker(ctx, t, ref, title) {
  const was = refsOf(t);
  ctx.change(t, { blocked_by: was.filter((r) => r !== ref) }, `No longer blocked by ${short(title, 30)}`, { blocked_by: was });
}

/** Stops `t` being blocked by anything. @param {Ctx} ctx @param {TaskItem} t */
export function clearBlockers(ctx, t) {
  const was = refsOf(t);
  ctx.change(t, { blocked_by: [] }, "Not blocked by anything", { blocked_by: was });
}

/**
 * The tasks finishing `t` frees: open ones it blocks whose other blockers
 * are all finished.
 * @param {Model} m @param {TaskItem} t @returns {TaskItem[]}
 */
export function freedBy(m, t) {
  return (t.blocking ?? [])
    .map((l) => m.task(l.ref))
    .filter((x) => !!x && isOpen(x.status))
    .filter((x) => openLinks(m, /** @type {TaskItem} */ (x).blocked_by).every((l) => l.ref === t.ref))
    .map((x) => /** @type {TaskItem} */ (x));
}

/**
 * Whether everything it waited for is done though its status still says
 * it waits (a status never clears itself): it can probably start.
 * @param {Model} m @param {TaskItem} t
 */
export const canStart = (m, t) => isOpen(t.status) && t.status === "blocked" && (t.blocked_by ?? []).length > 0 && openLinks(m, t.blocked_by).length === 0;

/**
 * What a row says about its dependencies: the open task it waits for (and
 * how many more), how many open tasks it holds up, or that it can start.
 * @param {{ t: TaskItem, ctx: Ctx }} p
 */
export function BlockTags({ t, ctx }) {
  const { m } = ctx;
  if (!isOpen(t.status)) return null;
  if (canStart(m, t)) return html`<span class="rdy" title="Its status still says it waits, but everything it waited for is done">Ready to start</span>`;
  const by = t.blocked ? openLinks(m, t.blocked_by) : [];
  const holds = openLinks(m, t.blocking).length;
  const first = by[0] && live(m, by[0]);
  const names = by.map((l) => live(m, l).title || "Untitled").join(", ");
  return html`${first &&
    html`<button class="blk" title=${`Waiting for ${names}: open it`}
      onClick=${(/** @type {Event} */ e) => {
        e.stopPropagation();
        ctx.select({ kind: "task", ref: first.ref });
      }}>Waiting for <b>${short(first.title || "Untitled", 28)}</b>${by.length > 1 ? ` +${by.length - 1}` : ""}</button>`}
    ${holds > 0 && html`<span class="blks" title=${`${holds} open ${holds === 1 ? "task waits" : "tasks wait"} for this one`}>holds up ${holds}</span>`}`;
}

/**
 * The last open task down `x`'s chain of blockers, when `x` itself waits:
 * the one that holds everything up. Null when `x` waits for nothing open.
 * @param {Model} m @param {TaskItem|TaskLink} x
 */
function rootOf(m, x) {
  /** @type {TaskItem|TaskLink|null} */
  let root = null;
  const seen = new Set([x.ref]);
  let at = m.task(x.ref);
  for (let i = 0; at && i < 30; i++) {
    const next = openLinks(m, at.blocked_by)[0];
    if (!next || seen.has(next.ref)) break;
    seen.add(next.ref);
    root = live(m, next);
    at = m.task(next.ref);
  }
  return root;
}

/**
 * One task in a box: its status, who has it and when it is due, opening
 * on a click; × takes the link away.
 * @param {{ x: TaskItem|TaskLink, ctx: Ctx, drop?: (() => void)|null, off?: string|null, badge?: unknown, sub?: unknown }} p
 */
function Dep({ x, ctx, drop, off, badge, sub }) {
  const { m } = ctx;
  const full = m.task(x.ref);
  const closed = !isOpen(x.status ?? "todo");
  const who = full?.assignees ?? [];
  return html`<div class=${`dr${closed ? " gone" : ""}`}>
    <${StatusIcon} t=${x} sm />
    <button class="lnk tt" title=${x.title} onClick=${() => ctx.follow(x.ref)}>${x.title || "Untitled"}</button>
    <span class="acts">${badge}${closed && html`<span class="faint">done</span>`}
      ${drop !== undefined && html`<button class="x" aria-label=${`Remove ${x.title}`} title=${off ?? "Remove"} disabled=${!drop || !!off} onClick=${() => drop?.()}>${ICON.x}</button>`}</span>
    ${!closed &&
    html`<span class="meta">${full?.status_option ?? STATUS[x.status ?? "todo"]}
      ${who.length > 0 && html`<span>·</span><${Avatars} ids=${who} m=${m} /><span>${who.map(m.first).join(", ")}</span>`}
      ${x.due && html`<span>·</span><span class=${`due ${dueClass(x.due, m.today)}`}>${dueLabel(x.due, m.today)}</span>`}</span>`}
    ${sub}
  </div>`;
}

/**
 * Text it waits for that is not a task (the database's Waiting On),
 * edited in place.
 * @param {{ value: string, ro: boolean, set: (v: string|null) => void }} p
 */
function Note({ value, ro, set }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  return html`<div class="dr note">
    ${ICON.note}
    ${ro
      ? html`<span class="tt">${value}</span>`
      : html`<input class="tt inl" value=${v} aria-label="What it waits for"
          onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)}
          onBlur=${() => v.trim() !== value && set(v.trim() || null)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
            if (e.key === "Enter") /** @type {HTMLElement} */ (e.currentTarget).blur();
            else if (e.key === "Escape") {
              e.stopPropagation();
              setV(value);
            }
          }} />`}
    <span class="acts">${!ro && html`<button class="x" aria-label="Remove the note" title="Remove" onClick=${() => set(null)}>${ICON.x}</button>`}</span>
    <span class="meta">Not a task</span>
  </div>`;
}

/**
 * The property that holds what a task waits for that is not a task.
 * @typedef {{ name: string, value: string, writable: boolean }} WaitNote
 */

/**
 * A task's dependencies in its pane (ADR 0032): a red box with what it
 * waits for (open tasks, each with the last open task down its chain, the
 * Waiting On note, then done ones), a green one when everything it waited
 * for is done but its status still says it waits, and a neutral one with
 * the tasks it holds up, marking those it is the last open blocker of.
 * Without any, a line of links.
 * @param {{ t: TaskItem, ctx: Ctx, ro: boolean, can: boolean, note: WaitNote|null }} p
 */
export function Dependencies({ t, ctx, ro, can, note }) {
  const { m } = ctx;
  const by = t.blocked_by ?? [];
  const holds = t.blocking ?? [];
  const edit = !ro && can;
  const open = isOpen(t.status);
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref, note });
  const openBy = openLinks(m, by);
  const doneBy = by.filter((l) => !openBy.includes(l));
  const text = open && note && typeof note.value === "string" ? note.value.trim() : "";
  const setNote = (/** @type {string|null} */ v) => note && ctx.change(t, { properties: { [note.name]: v } }, v ? "Note changed" : "Note removed");
  const drop = (/** @type {TaskLink} */ l) => (edit ? () => dropBlocker(ctx, t, l.ref, live(m, l).title) : undefined);
  const add = edit && html`<button class="act" id="task-blocker" onClick=${menu("t-blocker")}>${ICON.plus}Add <kbd>B</kbd></button>`;
  const doneRows = doneBy.map((l) => html`<${Dep} key=${l.ref} x=${live(m, l)} ctx=${ctx} drop=${drop(l)} />`);
  /** @type {unknown[]} */
  const out = [];
  if (open && canStart(m, t)) {
    out.push(html`<section class="dbox go" key="ready">
      <div class="dh">${ICON.unlock}Ready to start</div>
      <p class="dt">Its status still says ${t.status_option ?? STATUS.blocked}, but everything it waited for is done.</p>
      ${doneRows}
      ${!ro && html`<div class="df"><button class="btn primary sm" onClick=${() => ctx.change(t, { status: "in_progress" }, `Started: ${short(t.title)}`)}>Start</button>
        <button class="btn sm" onClick=${() => ctx.change(t, { status: "todo" }, `Back to To do: ${short(t.title)}`)}>Move to To do</button>
        <span class="grow"></span>${add}</div>`}
    </section>`);
  } else if (openBy.length || text) {
    const n = openBy.length + (text ? 1 : 0);
    out.push(html`<section class="dbox bad" key="waits">
      <div class="dh">${ICON.block}Waiting for ${n}<span class="grow"></span>
        ${openBy.length > 0 && text && html`<span class="sub">${openBy.length} ${openBy.length === 1 ? "task" : "tasks"}, a note</span>`}</div>
      ${openBy.map((l) => {
        const x = live(m, l);
        const root = rootOf(m, x);
        return html`<${Dep} key=${l.ref} x=${x} ctx=${ctx} drop=${drop(l)}
          sub=${root && html`<span class="chain">↳ which waits for <${StatusIcon} t=${root} sm /><button class="lnk" title=${root.title} onClick=${() => ctx.follow(root.ref)}>${root.title || "Untitled"}</button></span>`} />`;
      })}
      ${text && note && html`<${Note} value=${text} ro=${ro || !note.writable} set=${setNote} />`}
      ${doneRows}
      ${edit && html`<div class="df">${add}<span class="grow"></span>
        <button class="act" onClick=${() => {
          const was = by.map((l) => l.ref);
          /** @type {import("../types/views").UpdateTaskRequest} */
          const clear = { blocked_by: [] };
          /** @type {import("../types/views").UpdateTaskRequest} */
          const undo = { blocked_by: was };
          if (text && note?.writable) {
            clear.properties = { [note.name]: null };
            undo.properties = { [note.name]: text };
          }
          ctx.change(t, clear, "Not waiting for anything", undo);
        }}>Not blocked any more</button></div>`}
    </section>`);
  } else if (by.length) {
    out.push(html`<section class="dbox" key="waited">
      <div class="dh">${ICON.block}Waited for ${by.length}<span class="grow"></span><span class="sub">all done</span></div>
      ${doneRows}
      ${edit && html`<div class="df">${add}</div>`}
    </section>`);
  }
  if (holds.length) {
    const rows = holds.map((l) => {
      const x = live(m, l);
      const full = m.task(l.ref);
      const others = full ? openLinks(m, full.blocked_by).filter((y) => y.ref !== t.ref) : [];
      const waiting = isOpen(x.status ?? "todo");
      return { l, x, full, others, frees: waiting && !!full && !others.length };
    });
    const openN = rows.filter((r) => isOpen(r.x.status ?? "todo")).length;
    const frees = rows.filter((r) => r.frees).length;
    out.push(html`<section class="dbox" key="holds">
      <div class="dh">${ICON.fwd}${openN ? `Holding up ${openN}` : "Held up"}<span class="grow"></span>
        ${open && frees > 0 && html`<span class="sub">finishing it frees ${frees}</span>`}</div>
      ${rows.map(({ l, x, full, others, frees: f }) => html`<${Dep} key=${l.ref} x=${x} ctx=${ctx}
        drop=${edit && full?.writable ? () => full && dropBlocker(ctx, full, t.ref, t.title) : edit ? null : undefined}
        off=${edit && !full?.writable ? "Not loaded here, or read-only: change it from its own pane" : null}
        badge=${open && isOpen(x.status ?? "todo") && (f ? html`<span class="badge free">frees it</span>` : others.length > 0 && html`<span class="badge">+${others.length} more</span>`)}
        sub=${open && others.length > 0 && html`<span class="chain">also waits for ${others.map((y) => live(m, y).title || "Untitled").join(", ")}</span>`} />`)}
      ${edit && html`<div class="df"><button class="act" onClick=${menu("t-blocks")}>${ICON.plus}Add</button></div>`}
    </section>`);
  }
  if (edit && !out.length) out.push(html`<button class="act" key="by" id="task-blocker" onClick=${menu("t-blocker")}>${ICON.block}Blocked by…</button>`);
  if (edit && !holds.length) out.push(html`<button class="act" key="blocks" onClick=${menu("t-blocks")}>${ICON.fwd}Blocks a task…</button>`);
  return out;
}
