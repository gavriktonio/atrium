// @ts-check
// Dates, names and labels. Dates from the hub are `YYYY-MM-DD` in its time
// zone; "today" is the hub's date from the Today view when there is one.
// Calendar times are instants, shown in the device's time.

/** @typedef {import("../types/views").Priority} Priority */
/** @typedef {import("../types/views").MeetingItem} MeetingItem */
/** @typedef {import("../types/views").EventKind} EventKind */
/** @typedef {import("../types/views").TaskStatus} TaskStatus */

export const WD = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
export const WDL = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
export const MO = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
export const MOL = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/** @param {Date} d */
export const isoDate = (d) =>
  `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;

/** Days since the epoch of a `YYYY-MM-DD`, ignoring zones. @param {string} iso */
export const dnum = (iso) => Date.UTC(+iso.slice(0, 4), +iso.slice(5, 7) - 1, +iso.slice(8, 10)) / 864e5;

/** @param {string} iso @param {number} n */
export const addDays = (iso, n) => new Date((dnum(iso) + n) * 864e5).toISOString().slice(0, 10);

/** Days from `today` to `iso`. @param {string} iso @param {string} today */
export const daysFrom = (iso, today) => dnum(iso) - dnum(today);

/** 0 is Sunday. @param {string} iso */
export const dow = (iso) => new Date(dnum(iso) * 864e5).getUTCDay();
/** @param {string} iso */
export const dom = (iso) => +iso.slice(8, 10);
/** 0 is January. @param {string} iso */
export const mon = (iso) => +iso.slice(5, 7) - 1;

/** "Tue 10 Nov". @param {string} iso */
export const shortDate = (iso) => `${WD[dow(iso)]} ${dom(iso)} ${MO[mon(iso)]}`;

/** "Tuesday, 10 November". @param {string} iso */
export const longDate = (iso) => `${WDL[dow(iso)]}, ${dom(iso)} ${MOL[mon(iso)]}`;

/** The ISO week number. @param {string} iso */
export function weekNo(iso) {
  const d = new Date(dnum(iso) * 864e5);
  d.setUTCDate(d.getUTCDate() + 4 - (d.getUTCDay() || 7));
  return Math.ceil(((d.getTime() - Date.UTC(d.getUTCFullYear(), 0, 1)) / 864e5 + 1) / 7);
}

/** "Today", "Tomorrow", "Friday", "3 days overdue", "Mon 23 Nov". @param {string} due @param {string} today */
export function dueLabel(due, today) {
  const n = daysFrom(due, today);
  if (n < -1) return `${-n} days overdue`;
  if (n === -1) return "Yesterday";
  if (n === 0) return "Today";
  if (n === 1) return "Tomorrow";
  if (n < 7) return WDL[dow(due)];
  return shortDate(due);
}

/** @param {string} due @param {string} today */
export const dueClass = (due, today) => {
  const n = daysFrom(due, today);
  return n < 0 ? "over" : n === 0 ? "today" : "";
};

/** "just now", "5 min ago", "today at 14:02", "yesterday", "3 days ago". @param {string|null|undefined} at */
export function ago(at) {
  if (!at) return "never";
  const t = new Date(at);
  const mins = Math.round((Date.now() - t.getTime()) / 60000);
  if (mins < 1) return "just now";
  if (mins < 60) return `${mins} min ago`;
  const days = daysFrom(isoDate(new Date()), isoDate(t));
  if (days <= 0) return `today at ${clock(at)}`;
  if (days === 1) return "yesterday";
  if (days < 31) return `${days} days ago`;
  return `on ${t.getDate()} ${MO[t.getMonth()]}`;
}

export const today = () => isoDate(new Date());

/** @type {Record<TaskStatus, string>} */
export const STATUS = { todo: "To do", in_progress: "In progress", blocked: "Blocked", done: "Done", cancelled: "Cancelled" };

/** @type {Record<Priority|"none", string>} */
export const PRIORITY = { urgent: "Urgent", high: "High", medium: "Medium", low: "Low", none: "No priority" };

/** 0 is urgent, 4 is none. @param {Priority|null|undefined} p */
export const rank = (p) => (p ? { urgent: 0, high: 1, medium: 2, low: 3 }[p] : 4);

/** @param {TaskStatus|null|undefined} s */
export const isOpen = (s) => s !== "done" && s !== "cancelled";

/** Initials for an avatar. @param {string} name */
export const initials = (name) =>
  name
    .split(/[\s_@.]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => w[0].toUpperCase())
    .join("") || "?";

/** A stable colour slot (1–8) for a project without one chosen. @param {string} id */
export const hue = (id) => {
  let h = 0;
  for (const c of id) h = (h * 31 + c.charCodeAt(0)) >>> 0;
  return (h % 8) + 1;
};

const NUM = ["No", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Eleven", "Twelve"];
/** "Three", or "14". @param {number} n */
export const word = (n) => (n <= 12 ? NUM[n] : String(n));
/** "three", or "14". @param {number} n */
export const lw = (n) => word(n).toLowerCase();
/** @param {number} n @param {string} one @param {string} [many] */
export const pl = (n, one, many) => (n === 1 ? one : many ?? `${one}s`);
/** @param {string} s @param {number} [n] */
export const short = (s, n = 36) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);

/** Shorter names for some Notion property names; Notion's stays as the tooltip. */
const PROP_NAMES = /** @type {Record<string, string>} */ ({ "earliest start": "Starts", "start date": "Starts" });

/**
 * A property's name as the pane shows it, in sentence case ("Waiting On"
 * is "Waiting on"; "API Key" keeps its acronym).
 * @param {string} name
 */
export function propLabel(name) {
  const known = PROP_NAMES[name.trim().toLowerCase()];
  if (known) return known;
  return name.replace(/(?<=\s)([A-Z])([a-z]+)\b/g, (w, a, b) => a.toLowerCase() + b);
}
/**
 * How well a task matches a lowercase search: 2 its key exactly (`tas-12`),
 * 1 its title or part of its key, 0 not at all.
 * @param {{ title: string, key?: string | null }} t @param {string} needle
 */
export const taskHit = (t, needle) => {
  const key = (t.key ?? "").toLowerCase();
  return key && key === needle ? 2 : t.title.toLowerCase().includes(needle) || (key && key.includes(needle)) ? 1 : 0;
};

// ---- Calendar entries ----

/** "14:05" in the device's time. @param {string} at */
export const clock = (at) => {
  const d = new Date(at);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

/** Minutes after the device's midnight. @param {string} at */
export const minutes = (at) => {
  const d = new Date(at);
  return d.getHours() * 60 + d.getMinutes();
};

/** "14:30" for minutes after midnight. @param {number} m */
export const hhmm = (m) => `${String(Math.floor(m / 60)).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;

/** "45 min", "1 h 30 min", "2 h". @param {number} m */
export const dur = (m) => (m < 60 ? `${m} min` : m % 60 ? `${Math.floor(m / 60)} h ${m % 60} min` : `${m / 60} h`);

/** "All day", "14:00 – 15:30", or "from 22:00" / "until 09:00" across days. @param {MeetingItem} m @param {string} [day] */
export function whenLabel(m, day) {
  if (m.all_day) {
    if (m.start_date === m.end_date) return "All day";
    return day && m.end_date !== day ? `until ${WD[dow(m.end_date)]} ${dom(m.end_date)}` : day ? "All day" : `${shortDate(m.start_date)} – ${shortDate(m.end_date)}`;
  }
  const sDay = isoDate(new Date(m.start));
  const eDay = isoDate(new Date(new Date(m.end).getTime() - 1));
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
  return `${isoDate(d)}T${clock(at)}`;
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

// ---- Typed dates and the New task line ----

const DAYW = /** @type {Record<string, number>} */ ({ sun: 0, mon: 1, tue: 2, wed: 3, thu: 4, fri: 5, sat: 6 });
const MONS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYRE = "mon(?:day)?|tue(?:s(?:day)?)?|wed(?:nesday)?|thu(?:r(?:s(?:day)?)?)?|fri(?:day)?|sat(?:urday)?|sun(?:day)?";
const MONRE = "jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?";

/** A real calendar day. @param {string} iso */
const real = (iso) => {
  const d = new Date(`${iso}T00:00:00Z`);
  return !Number.isNaN(d.getTime()) && d.toISOString().slice(0, 10) === iso;
};

/**
 * A typed date: "fri", "friday", "tomorrow", "+3d", "in 2 weeks", "21 nov",
 * "nov 21", "2026-11-21". Whole day and month names only; impossible dates
 * are refused (null).
 * @param {string} str @param {string} today
 * @returns {string|null}
 */
export function parseDate(str, today) {
  const x = str.trim().toLowerCase();
  let m;
  if (/^(today|tod)$/.test(x)) return today;
  if (/^(tomorrow|tmrw|tom)$/.test(x)) return addDays(today, 1);
  if (x === "next week") return addDays(today, (8 - dow(today)) % 7 || 7);
  if ((m = x.match(new RegExp(`^(?:next |on |by )?(${DAYRE})$`)))) return addDays(today, (DAYW[m[1].slice(0, 3)] - dow(today) + 7) % 7 || 7);
  if ((m = x.match(/^in (\d+) (day|week)s?$/)) || (m = x.match(/^\+(\d+) ?(d|w)$/))) return addDays(today, +m[1] * (m[2][0] === "w" ? 7 : 1));
  if (/^\d{4}-\d{2}-\d{2}$/.test(x)) return real(x) ? x : null;
  const dm = x.match(new RegExp(`^(\\d{1,2}) ?(${MONRE})$`));
  const md = x.match(new RegExp(`^(${MONRE}) ?(\\d{1,2})$`));
  const day = dm ? +dm[1] : md ? +md[2] : 0;
  const mi = MONS.indexOf((dm ? dm[2] : md ? md[1] : "").slice(0, 3));
  if (mi < 0 || day < 1 || day > 31) return null;
  const y = +today.slice(0, 4);
  /** @param {number} year */
  const iso = (year) => `${year}-${String(mi + 1).padStart(2, "0")}-${String(day).padStart(2, "0")}`;
  // The next time that day comes round.
  const d = iso(y) < today ? iso(y + 1) : iso(y);
  return real(d) ? d : null;
}

/**
 * @typedef {{ t: string, p?: Priority, pr?: string, a?: string[], d?: string }} QuickParse
 * @typedef {{ id: string, name: string }} Named
 */

/**
 * Reads `!high`, `#project`, `@name` and a date out of one typed line; what
 * is left is the title. A date needs "by", "on" or "due" in front, or must
 * end the line; a count needs its unit ("in 3 days", "+3d"). A field in
 * `skip` (set by hand) keeps its word in the title.
 * @param {string} text @param {string} today
 * @param {{ projects: Named[], people: Named[], skip?: Set<string> }} o
 * @returns {QuickParse}
 */
export function parseQuick(text, today, { projects, people, skip = new Set() }) {
  /** @type {QuickParse} */
  const out = { t: "" };
  let t = ` ${text}`;
  /** @param {RegExp} re @param {(g: string) => boolean} fn */
  const take = (re, fn) => {
    t = t.replace(re, (all, g) => (fn(g) ? " " : all));
  };
  /** @param {string} s */
  const slug = (s) => s.toLowerCase().replace(/[^a-z0-9]/g, "");
  take(/\s!(urgent|high|medium|low)\b/i, (p) => {
    if (skip.has("p")) return false;
    out.p = /** @type {Priority} */ (p.toLowerCase());
    return true;
  });
  take(/\s#([\w-]+)/, (w) => {
    if (skip.has("pr")) return false;
    const k = slug(w);
    const P = projects.find((p) => slug(p.name).startsWith(k));
    if (!P || !k) return false;
    out.pr = P.id;
    return true;
  });
  take(/\s@([\p{L}\p{N}_-]+)/iu, (w) => {
    if (skip.has("a")) return false;
    const p = people.find((p) => p.name.split(/[\s_@]+/)[0].toLowerCase().startsWith(w.toLowerCase()));
    if (!p) return false;
    out.a = [p.id];
    return true;
  });
  /** @param {string} w */
  const day = (w) => {
    const d = !skip.has("d") && parseDate(w, today);
    if (!d) return false;
    out.d = d;
    return true;
  };
  take(/\s(?:by|on|due) (today|tomorrow)\b(?!['’])/i, day);
  take(/\s(today|tomorrow)\s*$/i, day);
  take(new RegExp(`\\s(?:by|on|due) (\\d{1,2} ?(?:${MONRE})|(?:${MONRE}) \\d{1,2})\\b`, "i"), day);
  take(new RegExp(`\\s(?:by|on|due) (${DAYRE})\\b`, "i"), day);
  take(/\s(in \d+ (?:days?|weeks?)|\+\d+ ?[dw])(?![a-z0-9])/i, day);
  take(/\s(next week)\s*$/i, day);
  out.t = t.replace(/\s+/g, " ").trim();
  return out;
}

/** A local time as RFC 3339 with this device's offset. @param {Date} d */
export function toRfc(d) {
  const off = -d.getTimezoneOffset();
  const pad = (/** @type {number} */ n) => String(Math.floor(Math.abs(n))).padStart(2, "0");
  const local = new Date(d.getTime() + off * 6e4).toISOString().slice(0, 19);
  return `${local}${off >= 0 ? "+" : "-"}${pad(off / 60)}:${pad(off % 60)}`;
}

/** When Snooze can bring an item back: later today, tomorrow, Monday, in a week. @param {Date} now @returns {[string, string, string][]} */
export function snoozeTimes(now) {
  const at = (/** @type {number} */ days, /** @type {number} */ hour) => {
    const d = new Date(now);
    d.setDate(d.getDate() + days);
    d.setHours(hour, 0, 0, 0);
    return d;
  };
  const later = now.getHours() < 15 ? at(0, 18) : new Date(now.getTime() + 3 * 36e5);
  const toMonday = ((8 - now.getDay()) % 7) || 7;
  const fmt = (/** @type {Date} */ d) => d.toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" });
  return [
    ["Later today", toRfc(later), fmt(later)],
    ["Tomorrow", toRfc(at(1, 9)), fmt(at(1, 9))],
    ["Next week", toRfc(at(toMonday, 9)), fmt(at(toMonday, 9))],
    ["In a week", toRfc(at(7, 9)), fmt(at(7, 9))],
  ];
}
