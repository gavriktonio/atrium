// @ts-check
// Task dependencies (ADR 0028): the tasks a task is blocked by and the
// ones it holds up. A task is blocked while its status says so or a task
// it is blocked by is still open (the hub's `blocked`); finishing that
// task frees it. Rows say what blocks them, and the pane lists both sides
// with a line to add more. Notion keeps them as the database's own
// `Blocked by` / `Blocking` relation, so they stay in one database.

import { html } from "../vendor/preact-htm.js";
import { isOpen, short, STATUS } from "./format.js";
import { StatusIcon } from "./sizes.js";
import { ICON } from "./parts.js";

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
 * What a row says about its dependencies: the open task blocking it (and
 * how many more), and how many open tasks it holds up.
 * @param {{ t: TaskItem, ctx: Ctx }} p
 */
export function BlockTags({ t, ctx }) {
  const { m } = ctx;
  if (!isOpen(t.status)) return null;
  const by = t.blocked ? openLinks(m, t.blocked_by) : [];
  const holds = openLinks(m, t.blocking).length;
  const first = by[0] && live(m, by[0]);
  const names = by.map((l) => live(m, l).title || "Untitled").join(", ");
  return html`${first &&
    html`<button class="blk" title=${`Blocked by ${names}: open it`}
      onClick=${(/** @type {Event} */ e) => {
        e.stopPropagation();
        ctx.select({ kind: "task", ref: first.ref });
      }}>Blocked by <b>${short(first.title || "Untitled", 28)}</b>${by.length > 1 ? ` +${by.length - 1}` : ""}</button>`}
    ${holds > 0 && html`<span class="blks" title=${`${holds} open ${holds === 1 ? "task waits" : "tasks wait"} for this one`}>Blocks ${holds}</span>`}`;
}

/**
 * One side of a task's dependencies in its pane.
 * @param {{ label: string, links: TaskLink[], ctx: Ctx, drop?: ((l: TaskLink) => void)|null, why?: (l: TaskLink) => string|null }} p
 */
function Side({ label, links, ctx, drop, why }) {
  const { m } = ctx;
  return html`${links.map((l) => {
    const x = live(m, l);
    const off = why?.(l) ?? null;
    return html`<div class="dep" key=${`${label}:${l.ref}`}>
      <${StatusIcon} t=${x} sm />
      <button class=${`lnk ell${isOpen(x.status ?? "todo") ? "" : " doneish"}`} title=${x.title} onClick=${() => ctx.select({ kind: "task", ref: l.ref })}>${x.title || "Untitled"}</button>
      <span class="faint small">${STATUS[x.status ?? "todo"]}</span>
      ${drop && html`<button class="x" aria-label=${`Remove ${x.title}`} title=${off ?? "Remove"} disabled=${!!off} onClick=${() => drop(l)}>×</button>`}
    </div>`;
  })}`;
}

/**
 * A task's dependencies in its pane: the tasks it is blocked by and the
 * ones it blocks, each opening on a click, with lines to add and remove.
 * @param {{ t: TaskItem, ctx: Ctx, ro: boolean, can: boolean }} p
 */
export function Dependencies({ t, ctx, ro, can }) {
  const { m } = ctx;
  const by = t.blocked_by ?? [];
  const holds = t.blocking ?? [];
  const edit = !ro && can;
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref });
  // Without any, a line of links instead of two empty sections.
  if (!by.length && !holds.length) {
    return edit
      ? html`<button class="act" id="task-blocker" onClick=${menu("t-blocker")}>${ICON.block}Blocked by…</button>
          <button class="act" onClick=${menu("t-blocks")}>${ICON.fwd}Blocks a task…</button>`
      : null;
  }
  const openBy = openLinks(m, by).length;
  return html`<section class="deps">
    <h4 class="caps">Blocked by
      ${by.length > 0 && html`<span class=${`pc${openBy ? " bad" : ""}`}>${openBy ? `${openBy} open` : "all done"}</span>`}
      <span class="grow"></span>
      ${edit && html`<button class="mini" id="task-blocker" onClick=${menu("t-blocker")}>Add…</button>`}
    </h4>
    ${by.length
      ? html`<${Side} label="by" links=${by} ctx=${ctx} drop=${edit ? (/** @type {TaskLink} */ l) => dropBlocker(ctx, t, l.ref, live(m, l).title) : null} />`
      : html`<p class="none">${edit ? "Nothing. Add a task that has to be finished first." : "Nothing."}</p>`}
    ${(holds.length > 0 || edit) &&
    html`<h4 class="caps">Blocking
        <span class="grow"></span>
        ${edit && html`<button class="mini" onClick=${menu("t-blocks")}>Add…</button>`}
      </h4>
      ${holds.length
        ? html`<${Side} label="holds" links=${holds} ctx=${ctx}
            drop=${edit ? (/** @type {TaskLink} */ l) => {
              const x = m.task(l.ref);
              if (x) dropBlocker(ctx, x, t.ref, t.title);
            } : null}
            why=${(/** @type {TaskLink} */ l) => (m.task(l.ref)?.writable ? null : "Not loaded here, or read-only: change it from its own pane")} />`
        : html`<p class="none">No task waits for this one.</p>`}`}
  </section>`;
}
