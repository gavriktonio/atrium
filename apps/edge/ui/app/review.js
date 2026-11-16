// @ts-check
// Review (tasks.review for every project): open tasks that are blocked or
// were and can now start,
// quiet while in progress, high priority but untouched, without anyone on
// them, or stale; then what was finished in the last 14 days. "Still
// relevant" clears a flag for this session (the hub cannot keep it yet).

import { html } from "../vendor/preact-htm.js";
import { isOpen, pl, word } from "./format.js";
import { focusLabel, SORT } from "./model.js";
import { Head, ICON, None, rootsOf, ScopeSeg, TaskRow } from "./parts.js";

/**
 * @typedef {import("../types/views").ReviewView} ReviewView
 * @typedef {import("../types/views").TaskWarning} TaskWarning
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./model.js").Scope} Scope
 */

/** @type {[TaskWarning, string, string][]} */
export const BUCKETS = [
  ["no_status", "No status", "Every task should have one. Which is it?"],
  ["blocked", "Waiting", "Waiting for a task or something else. Is it still?"],
  ["unblocked", "Ready to start", "Its status says it waits, but everything it waited for is done. Start it?"],
  ["idle_in_progress", "In progress, but quiet", "Marked in progress and not edited in 14 days."],
  ["idle_priority", "High priority, untouched", "Urgent or high, and not edited in 14 days."],
  ["unassigned", "Nobody on it", "Open, with no assignee, in a database that has one."],
  ["stale", "Stale", "Not edited in 30 days. Still worth keeping?"],
];

/** @param {{ ctx: Ctx, data: ReviewView|null, scope: Scope, setScope: (s: Scope) => void }} p */
export function Review({ ctx, data, scope, setScope }) {
  const { m } = ctx;
  const flagged = m.shown.filter((t) => isOpen(t.status) && m.flags.has(t.ref) && !ctx.relevant.has(t.ref) && m.scopeOk(t, scope));
  /** @param {TaskWarning} b */
  const of = (b) => flagged.filter((t) => (m.flags.get(t.ref) ?? []).includes(b)).sort(SORT.pri);
  // The hub's recently done tasks, and those finished here since it was read.
  const kept = [...ctx.kept.values()].map((k) => k.task).filter((t) => !(data?.done ?? []).some((d) => d.ref === t.ref));
  const done = [...kept, ...(data?.done ?? [])].filter((t) => m.inFocus(t.project, t.account) && m.scopeOk(t, scope)).sort(SORT.upd);
  // Folded until opened.
  const doneOpen = ctx.collapsed.has("rv:done");
  const here = flagged.filter((t) => BUCKETS.some(([b]) => (m.flags.get(t.ref) ?? []).includes(b)));
  const compact = ctx.ui.rows === "compact" && ctx.tier !== "narrow";
  const lede = !data
    ? "Reading every project's review…"
    : `${word(here.length)} open ${pl(here.length, "task")} ${here.length === 1 ? "needs" : "need"} a look${m.focus.size ? ` in ${focusLabel(m.tree, m.focus)}` : ""}.`;
  /** @param {string} id */
  const jumpTo = (id) => document.getElementById(id)?.scrollIntoView({ block: "start", behavior: "smooth" });
  return html`<${Head} title="Review" lede=${lede} tools=${html`<${ScopeSeg} value=${scope} onChange=${setScope} />`} />
    <div class="vbody" data-sc="review">
      <div class="strip even" style=${`--n:${BUCKETS.length}`}>
        ${BUCKETS.map(([b, label]) => html`<button key=${b} class="cell" onClick=${() => jumpTo(`rv-${b}`)} title="Go to this list">
          <span class="caps">${label}</span><span class="num">${of(b).length}</span></button>`)}
      </div>
      <p class="none" style="margin:8px 0 0">A task with two flags is in two lists. Overdue tasks are on Today.</p>
      <div class=${compact ? "compact" : ""}>
        ${BUCKETS.map(([b, label, why]) => {
          const ts = rootsOf(m, of(b));
          if (!ts.length) return null;
          const id = `rv:${b}`;
          const max = ctx.expanded.has(id) ? 1e9 : 6;
          return html`<div class="bucket" id=${`rv-${b}`} key=${b}>
            <div class="h2">${label} <small>${ts.length}</small></div><p>${why}</p>
            <div class="sheet">
              ${ts.slice(0, max).map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} review section=${b === "blocked" ? "blocked" : undefined} />`)}
              ${ts.length > max && html`<button class="more" onClick=${() => ctx.expand(id)}>Show ${ts.length - max} more</button>`}
            </div>
          </div>`;
        })}
        ${done.length > 0 &&
        html`<div class="bucket">
          <button class="h2 fold" onClick=${() => ctx.toggle("rv:done")} aria-expanded=${doneOpen}>
            <span class=${`chev${doneOpen ? " open" : ""}`}>${ICON.right}</span>Recently done <small>${done.length} in the last ${data?.done_days ?? 14} days</small></button>
          ${doneOpen &&
          html`<p>The last edit of each, most recent first.${data?.done_truncated ? " The hub lists at most 50 per project." : ""}</p>
            <div class="sheet">
              ${rootsOf(m, done).slice(0, ctx.expanded.has("rv:done") ? 1e9 : 8).map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} />`)}
              ${done.length > 8 && !ctx.expanded.has("rv:done") && html`<button class="more" onClick=${() => ctx.expand("rv:done")}>Show ${done.length - 8} more</button>`}
            </div>`}
        </div>`}
        ${data && !here.length && html`<${None}>Nothing is flagged here.<//>`}
        ${data && data.failed.length > 0 && html`<p class="note">${ICON.warn} The hub did not review ${data.failed.map((id) => m.project(id).name).join(", ")}.</p>`}
      </div>
    </div>`;
}
