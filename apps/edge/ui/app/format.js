// @ts-check
// Dates, names and labels. Dates from the hub are `YYYY-MM-DD` in its time
// zone; "today" is the hub's date from the Today view when there is one.

/** @typedef {import("../types/views").Priority} Priority */
/** @typedef {import("../types/views").MeetingItem} MeetingItem */
/** @typedef {import("../types/views").EventKind} EventKind */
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

// ---- Calendar entries: times are instants, shown in the device's time ----

/** "14:05" in the device's time. @param {string} at */
export const clock = (at) => new Date(at).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });

/** "All day", "14:00 – 15:30", or "from 22:00" / "until 09:00" across days. @param {MeetingItem} m @param {string} [day] */
export function whenLabel(m, day) {
  if (m.all_day) {
    return m.start_date === m.end_date ? "All day" : `${shortDate(m.start_date)} – ${shortDate(m.end_date)}`;
  }
  const s = new Date(m.start);
  const e = new Date(m.end);
  const sDay = isoDate(s);
  const eDay = isoDate(new Date(e.getTime() - 1));
  if (sDay === eDay) return `${clock(m.start)} – ${clock(m.end)}`;
  if (day === sDay) return `from ${clock(m.start)}`;
  if (day === eDay) return `until ${clock(m.end)}`;
  return day ? "All day" : `${shortDate(sDay)} ${clock(m.start)} – ${shortDate(eDay)} ${clock(m.end)}`;
}

/** Whether an entry has ended. @param {MeetingItem} m */
export const isPast = (m) => new Date(m.end).getTime() <= Date.now();

/** Whether an entry is going on now. @param {MeetingItem} m */
export const isNow = (m) => !m.all_day && new Date(m.start).getTime() <= Date.now() && !isPast(m);

/** The device's days an entry covers, as `YYYY-MM-DD`. @param {MeetingItem} m @returns {string[]} */
export function daysOf(m) {
  const first = m.all_day ? m.start_date : isoDate(new Date(m.start));
  const last = m.all_day ? m.end_date : isoDate(new Date(new Date(m.end).getTime() - 1));
  const out = [];
  for (let d = first; d <= last && out.length < 400; d = addDays(d, 1)) out.push(d);
  return out;
}

/** @type {Record<EventKind, string>} */
export const KIND = { meeting: "Meeting", time_off: "Time off", deadline: "Deadline", other: "Other" };

/** `YYYY-MM-DDTHH:MM` (an <input type="datetime-local"> value) for an instant. @param {string} at */
export function localInput(at) {
  const d = new Date(at);
  return `${isoDate(d)}T${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** RFC 3339 with the device's offset for a local `YYYY-MM-DDTHH:MM`. @param {string} local */
export function withOffset(local) {
  const d = new Date(local);
  const off = -d.getTimezoneOffset();
  const sign = off >= 0 ? "+" : "-";
  const a = Math.abs(off);
  return `${local}:00${sign}${String(Math.floor(a / 60)).padStart(2, "0")}:${String(a % 60).padStart(2, "0")}`;
}

/** The device's IANA time zone, e.g. `Europe/Amsterdam`. */
export const deviceZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone;
