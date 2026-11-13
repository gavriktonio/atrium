// @ts-check
// A task's status icon (ADR 0022): its shape is the task's size (a bolt
// for Quick, a block for Session, a mountain for Feature, a dashed circle
// without one), it fills from the bottom as the task gets done, and a
// parent task carries the number of its open subtasks at its corner. It
// stands wherever a task's status shows: rows, cards, pills, pickers and
// the breadcrumb of a subtask.

import { html } from "../vendor/preact-htm.js";
import { isOpen, STATUS } from "./format.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskLink} TaskLink
 * @typedef {import("../types/views").TaskSize} TaskSize
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {{ size?: TaskSize|null, status?: TaskStatus|null, subtasks?: unknown[], progress?: { done: number, total: number }|null, blocked?: boolean }} Iconic
 */

/** @type {[TaskSize, string, string][]} */
export const SIZES = [
  ["quick", "Quick", "under 30 minutes"],
  ["session", "Session", "one block of 1–3 hours"],
  ["feature", "Feature", "several sessions"],
];

/** @param {TaskSize|null|undefined} s */
export const sizeName = (s) => SIZES.find(([v]) => v === s)?.[1] ?? "No size";

/** @type {Record<TaskSize, string>} */
const SHAPES = {
  quick: '<path d="M10.6 1.2L3.2 10.1h5.1l-1.1 6.7 7.6-9.4H9.5z"/>',
  session: '<rect x="2.4" y="2.4" width="13.2" height="13.2" rx="3.2"/>',
  feature: '<path d="M1.2 16L6.4 6.6l2.5 3.9 2.9-5.6L16.8 16z"/>',
};
const NONE = '<circle cx="9" cy="9" r="6.4"/>';
/** How high each shape reaches, so the fill level matches what you see. */
const SPAN = { quick: [1.2, 16.8], session: [2.4, 15.6], feature: [4.9, 16], none: [2.6, 15.4] };

/** A task with subtasks, whatever its size. @param {Iconic} t */
export const isParent = (t) => (t.subtasks?.length ?? 0) > 0;

/** Its subtasks done, of all, at every depth (the hub counts them). @param {Iconic} t */
export const progressOf = (t) => t.progress ?? { done: 0, total: 0 };

/** A parent whose subtasks are all done while it is still open. @param {Iconic} t */
export function isReady(t) {
  const { done, total } = progressOf(t);
  return isParent(t) && isOpen(t.status ?? "todo") && total > 0 && done === total;
}

let uid = 0;

/** The icon as SVG text. @param {Iconic} t @param {{ plain?: boolean }} [o] `plain`: drawn as a task without subtasks */
export function iconSvg(t, o = {}) {
  const status = t.status ?? "todo";
  const open = isOpen(status);
  const parent = !o.plain && isParent(t);
  const { done, total } = progressOf(t);
  const p = !open ? 1 : parent ? (total ? done / total : 0) : status === "in_progress" ? 0.5 : 0;
  const shape = t.size ? SHAPES[t.size] : NONE;
  const [y0, y1] = SPAN[t.size ?? "none"];
  const id = `ico${uid++}`;
  // Blocked by its status, or by an open task it waits for (ADR 0028).
  const blocked = (status === "blocked" || !!t.blocked) && open;
  const fill = status === "cancelled" ? "var(--faint)" : "var(--accent)";
  const stroke = blocked ? "var(--bad)" : p > 0 ? fill : "var(--faint)";
  // A tick only where the shape has room for one: bolts and mountains are just full.
  const tick = !open && status !== "cancelled" && (!t.size || t.size === "session")
    ? '<path d="M6 9.4l2.1 2.1L12.2 7" fill="none" stroke="var(--accent-fg)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>'
    : "";
  const dash = blocked ? '<path d="M6 9h6" stroke="var(--bad)" stroke-width="1.8" stroke-linecap="round"/>' : "";
  const left = total - done;
  const count = parent && open && left > 0
    ? `<text x="17.6" y="18.6" text-anchor="middle" font-size="8" font-weight="700" fill="var(--fg)" stroke="var(--surface)" stroke-width="2.6" paint-order="stroke" stroke-linejoin="round" font-family="var(--sans)">${left}</text>`
    : "";
  return `<svg viewBox="0 0 18 18" class="ico" overflow="visible" aria-hidden="true">
    <defs><clipPath id="${id}"><rect x="-4" y="${(y0 + (y1 - y0) * (1 - p)).toFixed(2)}" width="26" height="26"/></clipPath></defs>
    <g fill="var(--surface)">${shape}</g><g clip-path="url(#${id})" fill="${fill}">${shape}</g>
    <g fill="none" stroke="${stroke}" stroke-width="1.5" stroke-linejoin="round"${t.size ? "" : ' stroke-dasharray="2.2 2"'}>${shape}</g>${tick}${dash}${count}</svg>`;
}

/** What the icon says, for its title. @param {Iconic} t */
export function iconTip(t) {
  const size = sizeName(t.size);
  const status = t.status ?? "todo";
  if (t.blocked && isOpen(status)) return `${size} · ${STATUS[status]}, blocked by an open task`;
  if (!isParent(t)) return `${size} · ${STATUS[status]}`;
  const { done, total } = progressOf(t);
  if (!isOpen(status)) return `${size} · ${STATUS[status]}`;
  if (isReady(t)) return `${size} · all subtasks done`;
  return `${size} · ${done} of ${total} subtasks done`;
}

/**
 * The status icon; a button when `onClick` is given.
 * @param {{ t: Iconic, sm?: boolean, onClick?: (e: MouseEvent) => void, disabled?: boolean, label?: string, plain?: boolean }} p
 */
export function StatusIcon({ t, sm, onClick, disabled, label, plain }) {
  const ready = !plain && isReady(t);
  const cls = `ico-b${sm ? " sm" : ""}${ready ? " ready" : ""}`;
  const svg = { __html: iconSvg(t, { plain }) };
  const tip = label ?? iconTip(t);
  return onClick
    ? html`<button class=${cls} onClick=${onClick} disabled=${disabled} aria-label=${tip} title=${tip} dangerouslySetInnerHTML=${svg}></button>`
    : html`<span class=${cls} title=${tip} dangerouslySetInnerHTML=${svg}></span>`;
}

/** A thin progress bar. @param {{ t: Iconic }} p */
export function Minibar({ t }) {
  const { done, total } = progressOf(t);
  return html`<span class="minibar" aria-hidden="true"><i style=${`width:${total ? (done / total) * 100 : 0}%`}></i></span>`;
}
