// @ts-check
// Dates, names and labels. Dates from the hub are `YYYY-MM-DD` in its time
// zone; "today" is the hub's date from the Today view when there is one.

/** @typedef {import("../types/views").Priority} Priority */
/** @typedef {import("../types/views").TaskStatus} TaskStatus */

/** @param {Date} d */
export const isoDate = (d) =>
  `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;

/** @param {string} iso */
const noon = (iso) => new Date(`${iso}T12:00:00`);

/** @param {string} iso @param {number} n */
export const addDays = (iso, n) => {
  const d = noon(iso);
  d.setDate(d.getDate() + n);
  return isoDate(d);
};

/** Days from `today` to `iso`. @param {string} iso @param {string} today */
export const daysFrom = (iso, today) => Math.round((noon(iso).getTime() - noon(today).getTime()) / 86400000);

/** @param {string} iso */
export const shortDate = (iso) => noon(iso).toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });

/** @param {string} iso */
export const longDate = (iso) => noon(iso).toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long" });

/** "Today", "Tomorrow", "3 days overdue", "Fri 13 Nov". @param {string} due @param {string} today */
export function dueLabel(due, today) {
  const n = daysFrom(due, today);
  if (n < -1) return `${-n} days overdue`;
  if (n === -1) return "Yesterday";
  if (n === 0) return "Today";
  if (n === 1) return "Tomorrow";
  return shortDate(due);
}

/** @param {string} due @param {string} today */
export const dueClass = (due, today) => {
  const n = daysFrom(due, today);
  return n < 0 ? "over" : n === 0 ? "today" : "";
};

/** "just now", "5 min ago", "at 14:02", "on 3 Nov". @param {string|null|undefined} at */
export function ago(at) {
  if (!at) return "never";
  const t = new Date(at);
  const mins = Math.round((Date.now() - t.getTime()) / 60000);
  if (mins < 1) return "just now";
  if (mins < 60) return `${mins} min ago`;
  if (t.toDateString() === new Date().toDateString()) {
    return `at ${t.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}`;
  }
  return `on ${t.toLocaleDateString(undefined, { day: "numeric", month: "short" })}`;
}

export const today = () => isoDate(new Date());

/** @type {Record<TaskStatus, string>} */
export const STATUS = { todo: "To do", in_progress: "In progress", blocked: "Blocked", done: "Done", cancelled: "Cancelled" };

/** @type {Record<Priority, string>} */
export const PRIORITY = { urgent: "Urgent", high: "High", medium: "Medium", low: "Low" };

/** @param {TaskStatus|null|undefined} s */
export const isOpen = (s) => s !== "done" && s !== "cancelled";

/** Initials for an avatar. @param {string} name */
export const initials = (name) =>
  name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => w[0].toUpperCase())
    .join("") || "?";

/** A stable colour slot (1–6) for a project. @param {string} id */
export const hue = (id) => {
  let h = 0;
  for (const c of id) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return (h % 6) + 1;
};
