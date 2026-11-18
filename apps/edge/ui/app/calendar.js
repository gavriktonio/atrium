// @ts-check
// Calendar entries (ADR 0016): the day as a timeline (Today), the
// Calendar screen (Week with hours, Month as a grid, Agenda as a list),
// one entry's pane (edit, delete) and the New entry sheet. Times are
// instants from the hub, shown in the device's time; new times are sent
// with the device's offset and time zone. In Week, an entry you can change
// drags to another time or day, and its top and bottom edges drag to a new
// start or end; in Month and the all-day row, entries drag to another day.

import { html, useEffect, useLayoutEffect, useRef, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import {
  addDays, ago, clock, daysFrom, daysOf, deviceZone, dnum, dom, dow, dur, hhmm, isOpen, isPast, KIND, localInput,
  longDate, minutes, MO, MOL, mon, pl, shortDate, short, WD, weekNo, whenLabel, withOffset,
} from "./format.js";
import { Empty, Head, ICON, None, PendingTag, pcolor, PMark, stepLabel, TaskRow } from "./parts.js";
import { isParent, sizeName, StatusIcon } from "./sizes.js";
import { Markdown } from "./notes.js";

/**
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").CalendarInfo} CalendarInfo
 * @typedef {import("../types/views").EventKind} EventKind
 * @typedef {import("../types/views").CreateMeetingRequest} CreateMeetingRequest
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {import("../types/views").MeetingBody} MeetingBody
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {{ mode: "week"|"month"|"agenda", week: string, day: string }} CalState
 */

/** @type {EventKind[]} */
const KINDS = ["meeting", "time_off", "deadline", "other"];

/** Whether the setting draws this entry behind the others: a personal (Google) entry of six hours or more. @param {Ctx} ctx @param {MeetingItem} m */
export const isBack = (ctx, m) =>
  ctx.ui.longBack !== false && !m.all_day && m.ref.startsWith("google:") && (new Date(m.end).getTime() - new Date(m.start).getTime()) / 60000 >= 360;

/** Entries the project filter and the calendar switches let through. @param {Ctx} ctx @param {MeetingItem[]} list */
export const visible = (ctx, list) => {
  const off = /** @type {string[]} */ (ctx.ui.calOff ?? []);
  return list.filter((m) => !off.includes(m.calendar) && ctx.m.meetingShown(m));
};

/** Entries on a device day, all-day first, then by start. @param {MeetingItem[]} list @param {string} day */
export const meetingsOn = (list, day) =>
  list.filter((m) => daysOf(m).includes(day)).sort((a, b) => Number(b.all_day) - Number(a.all_day) || (a.start < b.start ? -1 : 1));

/** The first day of the week holding `iso`, by the week-start setting. @param {Ctx} ctx @param {string} iso */
export const weekOf = (ctx, iso) => {
  const start = { Sunday: 0, Saturday: 6 }[/** @type {string} */ (ctx.ui.weekStart)] ?? 1;
  return addDays(iso, -((dow(iso) - start + 7) % 7));
};

/**
 * Places timed entries side by side where they overlap; background ones
 * span the column behind.
 * @param {Ctx} ctx @param {MeetingItem[]} list @param {string} day
 */
function layout(ctx, list, day) {
  const d0 = new Date(`${day}T00:00:00`).getTime();
  const out = list
    .filter((m) => !m.all_day)
    .map((m) => {
      const s = Math.max(0, (new Date(m.start).getTime() - d0) / 60000);
      const e = Math.min(24 * 60, (new Date(m.end).getTime() - d0) / 60000);
      return { m, sm: Math.round(s), em: Math.round(Math.max(e, s + 15)), back: isBack(ctx, m), col: 0, n: 1, hasBack: false };
    });
  /** @type {typeof out} */
  let cluster = [];
  /** @type {number[]} */
  let ends = [];
  let cend = -1;
  const flush = () => {
    const n = Math.max(...cluster.map((e) => e.col)) + 1;
    for (const e of cluster) e.n = n;
    cluster = [];
    ends = [];
  };
  for (const e of out.filter((e) => !e.back).sort((a, b) => a.sm - b.sm || b.em - a.em)) {
    if (cluster.length && e.sm >= cend) flush();
    let c = 0;
    while (ends[c] > e.sm) c++;
    e.col = c;
    ends[c] = e.em;
    cluster.push(e);
    cend = Math.max(cluster.length === 1 ? 0 : cend, e.em);
  }
  if (cluster.length) flush();
  const hasBack = out.some((e) => e.back);
  for (const e of out) e.hasBack = hasBack && !e.back;
  return out;
}

/** @typedef {ReturnType<typeof layout>[number]} Placed */

/** Minutes a dragged time snaps to. */
const SNAP = 15;

/**
 * An entry being dragged in Week: moved (`dd` days, `dm` minutes) or one
 * edge pulled `dm` minutes; `done` once dropped, until the change shows.
 * @typedef {{ ref: string, mode: "move"|"start"|"end", dd: number, dm: number, done?: boolean }} Drag
 */

/** `at` moved by days and minutes on the device's clock. @param {string} at @param {number} days @param {number} mins */
const shift = (at, days, mins) => {
  const d = new Date(at);
  d.setDate(d.getDate() + days);
  d.setMinutes(d.getMinutes() + mins);
  return d.toISOString();
};

/** The entry as the drag would leave it. @param {MeetingItem} m @param {Drag} g @returns {MeetingItem} */
function dragged(m, g) {
  const span = Date.parse(m.end) - Date.parse(m.start);
  if (g.mode === "start") {
    const start = shift(m.start, 0, Math.min(g.dm, span / 60000 - SNAP));
    return { ...m, start };
  }
  if (g.mode === "end") return { ...m, end: shift(m.end, 0, Math.max(g.dm, SNAP - span / 60000)) };
  return { ...m, start: shift(m.start, g.dd, g.dm), end: shift(m.end, g.dd, g.dm) };
}

/** The change that moves a timed entry to `to`'s times. @param {MeetingItem} to @returns {UpdateMeetingRequest} */
const timesOf = (to) => ({ start: withOffset(localInput(to.start)), end: withOffset(localInput(to.end)), timezone: deviceZone() });

/** One timed entry in a column; `grab` makes it draggable. @param {{ e: Placed, h0: number, hh: number, gutter: number, ctx: Ctx, grab?: (ev: PointerEvent, m: MeetingItem) => void, dragging?: boolean }} p */
function Block({ e, h0, hh, gutter, ctx, grab, dragging }) {
  const { m } = e;
  const top = ((e.sm - h0 * 60) / 60) * hh;
  const h = Math.max(20, ((e.em - e.sm) / 60) * hh - 2);
  const sel = ctx.sel?.kind === "meeting" && ctx.sel.ref === m.ref;
  const pos = e.back
    ? `left:${gutter}px;right:0`
    : `left:calc(${gutter}px + (100% - ${gutter}px) * ${e.col / e.n} + ${e.hasBack ? 12 : 0}px);width:calc((100% - ${gutter}px) * ${1 / e.n} - ${e.hasBack ? 15 : 3}px)`;
  return html`<button class=${`ev${h < 36 ? " short" : ""}${isPast(m) ? " past" : ""}${e.back ? " back" : ""}${sel ? " sel" : ""}${grab ? " grab" : ""}${dragging ? " dragging" : ""}`}
      style=${`--c:${pcolor(ctx.m, m.project)};top:${top}px;height:${h}px;${pos};z-index:${dragging ? 4 : e.back ? 1 : 2}`}
      title=${m.title} onClick=${() => ctx.select({ kind: "meeting", ref: m.ref })} onPointerDown=${grab && ((/** @type {PointerEvent} */ ev) => grab(ev, m))}>
    <b>${m.title}</b><span>${clock(m.start)} – ${clock(m.end)}${m.location && h >= 50 ? ` · ${m.location.split(",")[0]}` : ""}</span>
    ${grab && html`<i class="rz top" data-rz="start"></i><i class="rz bot" data-rz="end"></i>`}
  </button>`;
}

/** Today's timed entries as a timeline, with the time now. @param {{ ctx: Ctx, list: MeetingItem[], day: string }} p */
export function Timeline({ ctx, list, day }) {
  const evs = layout(ctx, list, day);
  const [, tick] = useState(0);
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 60000);
    return () => clearInterval(t);
  }, []);
  if (!evs.length) return html`<${None}>Nothing on the calendar.<//>`;
  const hh = 40;
  const h0 = Math.min(9, Math.floor(Math.min(...evs.map((e) => e.sm)) / 60));
  const h1 = Math.max(18, Math.ceil(Math.max(...evs.map((e) => e.em)) / 60));
  const now = minutes(new Date().toISOString());
  const hrs = [];
  for (let h = h0; h <= h1; h++) hrs.push(html`<div class="hr" key=${h} style=${`top:${(h - h0) * hh}px`}><span>${String(h).padStart(2, "0")}:00</span></div>`);
  return html`<div class="tl" style=${`height:${(h1 - h0) * hh + 8}px`}>
    ${hrs}
    ${evs.map((e) => html`<${Block} key=${e.m.ref} e=${e} h0=${h0} hh=${hh} gutter=${44} ctx=${ctx} />`)}
    ${day === ctx.m.today && now >= h0 * 60 && now <= h1 * 60 && html`<div class="now" style=${`top:${((now - h0 * 60) / 60) * hh}px`}><span>${hhmm(now)}</span></div>`}
  </div>`;
}

/** An entry as one line of a day's list. @param {{ ctx: Ctx, m: MeetingItem, day: string, wide?: boolean }} p */
export function AgendaRow({ ctx, m, day, wide }) {
  const past = isPast(m) && !m.all_day;
  return html`<button class=${`arow${past ? " past" : ""}`} style=${wide ? "grid-template-columns:118px minmax(0,1fr)" : undefined} data-row=${`meeting:${m.ref}`}
      onClick=${() => ctx.select({ kind: "meeting", ref: m.ref })}>
    <span class="w">${wide ? `${shortDate(m.all_day ? m.start_date : day)}${m.all_day ? "" : ` ${clock(m.start)}`}` : whenLabel(m, day)}</span>
    <span class="t"><span class="sq" style=${`--c:${pcolor(ctx.m, m.project)}`}></span><span>${m.title}</span><${PendingTag} mark=${ctx.mark(m.ref)} />${!m.writable && !m.ref.startsWith("new:") && html`<span class="rolock" title="Read-only">${ICON.lock}</span>`}</span>
  </button>`;
}

/** A day's entries as lines. @param {{ ctx: Ctx, list: MeetingItem[], day: string }} p */
export const DayList = ({ ctx, list, day }) => meetingsOn(list, day).map((m) => html`<${AgendaRow} key=${m.ref} ctx=${ctx} m=${m} day=${day} />`);

/** A task with a date in a grid: its box and title, draggable to another day. @param {{ t: TaskItem, ctx: Ctx, style?: string }} p */
function TaskChip({ t, ctx, style }) {
  return html`<div class=${`tchip${isOpen(t.status) ? "" : " done"}`} style=${`--c:${pcolor(ctx.m, t.project)};${style ?? ""}`} tabindex="0"
      draggable=${t.writable} data-row=${`task:${t.ref}`} title=${t.title}
      onDragStart=${(/** @type {DragEvent} */ e) => e.dataTransfer?.setData("text/x-atrium-task", t.ref)}
      onClick=${() => ctx.select({ kind: "task", ref: t.ref })}>
    <${StatusIcon} t=${t} sm onClick=${(/** @type {MouseEvent} */ e) => { e.stopPropagation(); isParent(t) && isOpen(t.status) ? ctx.select({ kind: "task", ref: t.ref }) : ctx.tick(t, e.shiftKey); }} disabled=${!t.writable}
      label=${isParent(t) && isOpen(t.status) ? undefined : `${sizeName(t.size)} · ${stepLabel(t.status)} (click) · ${stepLabel(t.status, true)} (Shift-click)`} />
    <span>${t.title}</span>
  </div>`;
}

/** The drag data of an entry dragged from `day`. */
const MEETING_DRAG = "text/x-atrium-meeting";

/** Lets an entry be dragged to another day (Month, the all-day row). @param {MeetingItem} m @param {string} day */
const dragMeeting = (m, day) =>
  m.writable
    ? { draggable: true, onDragStart: (/** @type {DragEvent} */ e) => e.dataTransfer?.setData(MEETING_DRAG, JSON.stringify({ ref: m.ref, day })) }
    : {};

/** Moves an entry by whole days, keeping its times. @param {Ctx} ctx @param {MeetingItem} m @param {number} n */
function moveDays(ctx, m, n) {
  if (!n) return;
  if (m.all_day) {
    const d = addDays(m.start_date, n);
    return ctx.updateMeeting(m, { date: d }, `Moved to ${shortDate(d)}: ${short(m.title, 28)}`);
  }
  const to = dragged(m, { ref: m.ref, mode: "move", dd: n, dm: 0 });
  ctx.updateMeeting(m, timesOf(to), `Moved to ${shortDate(localInput(to.start).slice(0, 10))}: ${short(m.title, 28)}`);
}

/**
 * Drop a dragged task here to move its date, or a dragged entry to move
 * it to this day.
 * @param {Ctx} ctx @param {string} day @param {(ref: string) => MeetingItem|undefined} [find]
 */
function dropDay(ctx, day, find) {
  /** @param {DragEvent} e */
  const takes = (e) => !!e.dataTransfer?.types.includes("text/x-atrium-task") || (!!find && !!e.dataTransfer?.types.includes(MEETING_DRAG));
  return {
    "data-drop": day,
    onDragOver: (/** @type {DragEvent} */ e) => {
      if (!takes(e)) return;
      e.preventDefault();
      /** @type {HTMLElement} */ (e.currentTarget).classList.add("over");
    },
    onDragLeave: (/** @type {DragEvent} */ e) => /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over"),
    onDrop: (/** @type {DragEvent} */ e) => {
      /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over");
      const md = find && e.dataTransfer?.getData(MEETING_DRAG);
      if (md) {
        e.preventDefault();
        const { ref, day: from } = JSON.parse(md);
        const x = find(ref);
        if (x) moveDays(ctx, x, dnum(day) - dnum(from));
        return;
      }
      const ref = e.dataTransfer?.getData("text/x-atrium-task");
      const t = ref && ctx.m.task(ref);
      if (!t || t.due === day) return;
      e.preventDefault();
      ctx.change(t, { due: day }, `Due ${shortDate(day)}: ${short(t.title, 28)}`);
    },
  };
}

/**
 * Dragging timed entries in Week's columns: a press on an entry, then a
 * move past a few pixels (or, by touch, a long press) starts a drag; the
 * drop sends the new times. Esc cancels.
 * @param {Ctx} ctx @param {MeetingItem[]} meetings @param {number} hh
 */
function useWeekDrag(ctx, meetings, hh) {
  const [drag, setDrag] = useState(/** @type {Drag|null} */ (null));
  // A dropped entry keeps its new place until the change shows in the list.
  useEffect(() => {
    if (!drag?.done) return;
    const t = setTimeout(() => setDrag(null), 4000);
    return () => clearTimeout(t);
  }, [drag?.done]);
  useEffect(() => {
    if (drag?.done) setDrag(null);
  }, [meetings]);
  /** @param {PointerEvent} ev @param {MeetingItem} m */
  const grab = (ev, m) => {
    if (ev.button !== 0 || drag) return;
    const el = /** @type {HTMLElement} */ (ev.currentTarget);
    const cols = [...(el.closest(".wkb")?.querySelectorAll(".wkc") ?? [])].map((c) => c.getBoundingClientRect());
    /** @param {number} x */
    const col = (x) => {
      const i = cols.findIndex((r) => x < r.right);
      return i < 0 ? cols.length - 1 : i;
    };
    const mode = /** @type {Drag["mode"]} */ (/** @type {HTMLElement} */ (ev.target).dataset?.rz ?? "move");
    const x0 = ev.clientX;
    const y0 = ev.clientY;
    const c0 = col(x0);
    const touch = ev.pointerType === "touch";
    let live = false;
    /** @type {Drag} */
    let g = { ref: m.ref, mode, dd: 0, dm: 0 };
    const start = () => {
      live = true;
      setDrag(g);
    };
    const press = touch ? setTimeout(() => (start(), navigator.vibrate?.(10)), 350) : 0;
    /** @param {PointerEvent} e */
    const onMove = (e) => {
      if (e.pointerId !== ev.pointerId) return;
      if (!live) {
        if (Math.hypot(e.clientX - x0, e.clientY - y0) < (touch ? 8 : 4)) return;
        // A touch that moves before the long press scrolls instead.
        if (touch) return end();
        start();
      }
      const dm = Math.round(((e.clientY - y0) / hh) * (60 / SNAP)) * SNAP;
      const dd = mode === "move" ? col(e.clientX) - c0 : 0;
      if (dm !== g.dm || dd !== g.dd) setDrag((g = { ...g, dm, dd }));
    };
    /** @param {PointerEvent} e */
    const onUp = (e) => {
      if (e.pointerId !== ev.pointerId) return;
      const was = live;
      end();
      if (!was) return;
      // The click that ends a drag does not open the entry.
      window.addEventListener("click", swallow, { capture: true, once: true });
      setTimeout(() => window.removeEventListener("click", swallow, true), 0);
      if (!g.dm && !g.dd) return setDrag(null);
      const to = dragged(m, g);
      setDrag({ ...g, done: true });
      const span = `${clock(to.start)} – ${clock(to.end)}`;
      ctx.updateMeeting(m, timesOf(to), g.dd ? `Moved to ${shortDate(localInput(to.start).slice(0, 10))}, ${span}` : `Now ${span}`);
    };
    /** @param {Event} e */
    const swallow = (e) => e.stopPropagation();
    /** @param {KeyboardEvent} e */
    const onKey = (e) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      end();
      setDrag(null);
    };
    /** @param {TouchEvent} e */
    const noScroll = (e) => live && e.cancelable && e.preventDefault();
    /** @param {Event} e */
    const noMenu = (e) => e.preventDefault();
    const end = () => {
      clearTimeout(press);
      live = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("touchmove", noScroll);
      window.removeEventListener("contextmenu", noMenu);
    };
    /** @param {PointerEvent} e */
    const cancel = (e) => {
      if (e.pointerId !== ev.pointerId) return;
      end();
      setDrag(null);
    };
    if (!touch) ev.preventDefault();
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("touchmove", noScroll, { passive: false });
    if (touch) window.addEventListener("contextmenu", noMenu);
  };
  /** The list with the dragged entry where the drag puts it. @param {MeetingItem[]} list */
  const place = (list) => (drag ? list.map((x) => (x.ref === drag.ref ? dragged(x, drag) : x)) : list);
  return { drag, grab, place };
}

/**
 * The Calendar screen.
 * @param {{ ctx: Ctx, meetings: MeetingItem[], loaded: boolean, available: boolean, cal: CalState, setCal: (c: Partial<CalState>) => void, truncated: boolean }} p
 */
export function Calendar({ ctx, meetings, loaded, available, cal, setCal, truncated }) {
  const { m } = ctx;
  const narrow = ctx.tier === "narrow";
  const today = m.today;
  const list = visible(ctx, meetings);
  /** @param {string} ref */
  const find = (ref) => list.find((x) => x.ref === ref);
  const hh = 38;
  const { drag, grab, place } = useWeekDrag(ctx, meetings, hh);
  const mode = narrow ? (cal.mode === "month" ? "month" : "agenda") : cal.mode;
  const unit = mode === "month" ? "month" : "week";
  const wk = weekOf(ctx, cal.week);
  const days = [0, 1, 2, 3, 4, 5, 6].map((n) => addDays(wk, n));
  const last = days[6];
  // Your tasks with a date sit in the grids, by the setting.
  const due = ctx.ui.calTasks === false ? [] : m.shown.filter((t) => t.due && m.isMine(t));
  /** @param {number} n */
  const move = (n) => {
    if (!n) return setCal({ week: weekOf(ctx, today), day: today });
    if (mode !== "month") return setCal({ week: addDays(cal.week, 7 * n) });
    const mid = addDays(wk, 3);
    const first = new Date(Date.UTC(+mid.slice(0, 4), mon(mid) + n, 1)).toISOString().slice(0, 10);
    const here = first.slice(0, 7) === today.slice(0, 7);
    setCal({ week: weekOf(ctx, here ? today : addDays(first, 6)), day: here ? today : first });
  };
  /** @param {string} d */
  const openWeek = (d) => setCal({ week: weekOf(ctx, d), mode: "week", day: d });
  const modes = /** @type {[CalState["mode"], string][]} */ (narrow ? [["agenda", "Agenda"], ["month", "Month"]] : [["week", "Week"], ["month", "Month"], ["agenda", "Agenda"]]);
  const tools = html`
    <div class="calnav">
      <button class="ib" onClick=${() => move(-1)} title=${`Previous ${unit}`} aria-label=${`Previous ${unit}`}>${ICON.left}</button>
      <button class="btn quiet" onClick=${() => move(0)}>Today</button>
      <button class="ib" onClick=${() => move(1)} title=${`Next ${unit}`} aria-label=${`Next ${unit}`}>${ICON.right}</button>
    </div>
    <div class="seg">${modes.map(([v, l]) => html`<button key=${v} class=${mode === v ? "on" : ""} aria-pressed=${mode === v} onClick=${() => setCal({ mode: v })}>${l}</button>`)}</div>
    ${!narrow && html`<button class="btn" onClick=${() => ctx.newMeeting(cal.day)}>${ICON.plus}New entry</button>`}`;
  if (!available) {
    return html`<${Head} title="Calendar" tools=${tools} /><div class="vbody"><${Empty} title="Calendars are not shared with this device">
      Give its token the calendar scopes on the hub: <code>atrium-hub token grant <name> --scope meetings:read --scope meetings:write:<account></code><//></div>`;
  }
  const from = wk <= today && today <= last ? today : wk;
  let title = "Calendar";
  /** @type {unknown} */
  let lede = `Three weeks from ${shortDate(from)}, with your deadlines.`;
  /** @type {unknown} */
  let body;
  if (mode === "week") {
    const h0 = 7;
    const h1 = 22;
    const allday = list.filter((x) => x.all_day && x.start_date <= last && x.end_date >= wk);
    const nEv = list.filter((x) => daysOf(x).some((d) => d >= wk && d <= last)).length;
    const nDue = due.filter((t) => /** @type {string} */ (t.due) >= wk && /** @type {string} */ (t.due) <= last && isOpen(t.status)).length;
    const now = minutes(new Date().toISOString());
    title = mon(wk) === mon(last) ? `${dom(wk)} – ${dom(last)} ${MOL[mon(last)]}` : `${dom(wk)} ${MO[mon(wk)]} – ${dom(last)} ${MO[mon(last)]}`;
    lede = `Week ${weekNo(addDays(wk, 3))} · ${nEv} ${pl(nEv, "entry", "entries")}${nDue ? `, ${nDue} ${pl(nDue, "task")} due` : ""}.`;
    const hrs = [];
    for (let h = h0 + 1; h < h1; h++) hrs.push(html`<span key=${h} style=${`top:${(h - h0) * hh}px`}>${String(h).padStart(2, "0")}:00</span>`);
    body = html`<div class="wk">
        <div class="wkh"><span></span>${days.map((d) => html`<div key=${d} class=${`d${d === today ? " today" : ""}`} ...${dropDay(ctx, d, find)}><span class="caps">${WD[dow(d)]}</span><b>${dom(d)}</b></div>`)}</div>
        <div class="wka"><span class="lab">all day</span>
          ${allday.map((x) => {
            const a = Math.max(0, dnum(x.start_date) - dnum(wk));
            const b = Math.min(6, dnum(x.end_date) - dnum(wk));
            return html`<button key=${x.ref} class="adchip" style=${`--c:${pcolor(m, x.project)};grid-column:${a + 2} / span ${b - a + 1}`} ...${dragMeeting(x, x.start_date)}
              onClick=${() => ctx.select({ kind: "meeting", ref: x.ref })}>${x.title}</button>`;
          })}
          ${days.map((d, i) => due.filter((t) => t.due === d).map((t) => html`<${TaskChip} key=${t.ref} t=${t} ctx=${ctx} style=${`grid-column:${i + 2}`} />`))}
        </div>
        <div class="wkb" style=${`--hh:${hh}px;height:${(h1 - h0) * hh}px`}>
          <div class="hrs">${hrs}</div>
          ${days.map((d) => html`<div key=${d} class=${`wkc${d === today ? " today" : ""}`} ...${dropDay(ctx, d, find)}>
            ${layout(ctx, meetingsOn(place(list), d), d).map((e) => html`<${Block} key=${e.m.ref} e=${e} h0=${h0} hh=${hh} gutter=${0} ctx=${ctx}
              grab=${e.m.writable ? grab : undefined} dragging=${drag?.ref === e.m.ref} />`)}
            ${d === today && now >= h0 * 60 && now <= h1 * 60 && html`<div class="nowl" style=${`top:${((now - h0 * 60) / 60) * hh}px`}></div>`}
          </div>`)}
        </div>
      </div>
      <p class="none" style="margin-top:10px">Drag an entry to another time or day, or its top or bottom edge to change when it starts or ends.${ctx.ui.calTasks === false ? "" : " Your tasks with a due date sit in the all-day row; drag one to another day to move its date."}</p>`;
  } else if (mode === "month") {
    const mid = addDays(wk, 3);
    const y = +mid.slice(0, 4);
    const mo = mon(mid);
    const first = `${mid.slice(0, 7)}-01`;
    const end = new Date(Date.UTC(y, mo + 1, 0)).toISOString().slice(0, 10);
    const g0 = weekOf(ctx, first);
    const weeks = Math.ceil((dnum(end) - dnum(g0) + 1) / 7);
    const nEv = list.filter((x) => x.start_date <= end && x.end_date >= first).length;
    const nDue = due.filter((t) => /** @type {string} */ (t.due) >= first && /** @type {string} */ (t.due) <= end && isOpen(t.status)).length;
    const picked = cal.day >= first && cal.day <= end ? cal.day : first;
    /** @param {string} d */
    const cell = (d) => {
      const cls = `moc${d === today ? " today" : ""}${d < first || d > end ? " out" : ""}`;
      const ms = meetingsOn(list, d);
      const ts = due.filter((t) => t.due === d);
      if (narrow) {
        const dots = [
          ...ms.filter((x) => !isBack(ctx, x)).map((x) => html`<i style=${`--c:${pcolor(m, x.project)}`}></i>`),
          ...ts.filter((t) => isOpen(t.status)).map((t) => html`<i class="t" style=${`--c:${pcolor(m, t.project)}`}></i>`),
        ].slice(0, 4);
        return html`<div key=${d} class=${`${cls}${d === picked ? " picked" : ""}`} role="button" tabindex="0"
            aria-label=${`${longDate(d)}: ${ms.length} ${pl(ms.length, "entry", "entries")}, ${ts.length} ${pl(ts.length, "task")}`}
            onClick=${() => setCal({ day: d })} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && setCal({ day: d })}>
          <span class="mod">${dom(d)}</span><span class="dots">${dots}</span></div>`;
      }
      const items = [
        ...ms.map((x) => html`<button key=${x.ref} class=${`moe${x.all_day ? " ad" : ""}${isBack(ctx, x) ? " back" : ""}${isPast(x) ? " past" : ""}${ctx.sel?.kind === "meeting" && ctx.sel.ref === x.ref ? " sel" : ""}`}
            style=${`--c:${pcolor(m, x.project)}`} title=${`${x.title}${x.all_day ? "" : `, ${clock(x.start)} – ${clock(x.end)}`}`} ...${dragMeeting(x, d)}
            onClick=${() => ctx.select({ kind: "meeting", ref: x.ref })}>${x.all_day ? null : html`<time>${clock(x.start)}</time>`}<span>${x.title}</span></button>`),
        ...ts.map((t) => html`<${TaskChip} key=${t.ref} t=${t} ctx=${ctx} />`),
      ];
      const room = 4;
      const more = items.length - room;
      return html`<div key=${d} class=${cls} ...${dropDay(ctx, d, find)}>
        <button class="mod" onClick=${() => openWeek(d)} title=${`Open the week of ${shortDate(d)}`}>${dom(d) === 1 || d === g0 ? `${dom(d)} ${MO[mon(d)]}` : dom(d)}</button>
        ${items.slice(0, more > 0 ? room - 1 : room)}
        ${more > 0 && html`<button class="momore" onClick=${() => openWeek(d)}>${more + 1} more</button>`}
      </div>`;
    };
    const rows = [];
    for (let w = 0; w < weeks; w++) {
      const r0 = addDays(g0, w * 7);
      rows.push(html`<div class="mow" key=${r0}>
        ${!narrow && html`<button class="mown" onClick=${() => openWeek(r0)} title=${`Open week ${weekNo(addDays(r0, 3))}`}>${weekNo(addDays(r0, 3))}</button>`}
        ${[0, 1, 2, 3, 4, 5, 6].map((n) => cell(addDays(r0, n)))}
      </div>`);
    }
    const pts = due.filter((t) => t.due === picked);
    const pms = meetingsOn(list, picked);
    title = `${MOL[mo]} ${y}`;
    lede = `${nEv} ${pl(nEv, "entry", "entries")}${nDue ? `, ${nDue} ${pl(nDue, "task")} due` : ""}.`;
    const d0 = dow(g0);
    body = html`<div class=${`mo${narrow ? " small" : ""}`}>
        <div class="moh">${!narrow && html`<span></span>`}${[0, 1, 2, 3, 4, 5, 6].map((n) => html`<span key=${n} class="caps">${WD[(d0 + n) % 7]}</span>`)}</div>
        ${rows}
      </div>
      ${narrow
        ? html`<div class="agd" style="margin-top:16px">
            <div class="gh caps">${picked === today ? "Today · " : ""}${longDate(picked)}<span class="rule"></span></div>
            ${pms.map((x) => html`<${AgendaRow} key=${x.ref} ctx=${ctx} m=${x} day=${picked} />`)}
            ${pts.length > 0 && html`<div class="sheet" style="margin-top:6px">${pts.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} hideMe />`)}</div>`}
            ${!pms.length && !pts.length && html`<${None}>Nothing on this day.<//>`}
          </div>`
        : html`<p class="none" style="margin-top:10px">Drag an entry or a task to another day to move it. A day's number, or a week's number on the left, opens that week.</p>`}`;
  } else {
    const out = [];
    for (let d = from; d <= addDays(from, 20); d = addDays(d, 1)) {
      const ms = meetingsOn(list, d);
      const ts = due.filter((t) => t.due === d && isOpen(t.status));
      if (!ms.length && !ts.length) continue;
      const n = daysFrom(d, today);
      out.push(html`<div class="agd" key=${d}>
        <div class="gh caps">${n === 0 ? "Today · " : n === 1 ? "Tomorrow · " : ""}${longDate(d)}<span class="rule"></span></div>
        ${ms.map((x) => html`<${AgendaRow} key=${x.ref} ctx=${ctx} m=${x} day=${d} />`)}
        ${ts.length > 0 && html`<div class=${`sheet${ctx.ui.rows === "compact" && !narrow ? " compact" : ""}`} style="margin-top:6px">${ts.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} hideMe />`)}</div>`}
      </div>`);
    }
    body = out.length ? out : html`<${None}>Nothing in these three weeks.<//>`;
  }
  return html`<${Head} title=${title} lede=${lede} tools=${tools} />
    <div class="vbody" data-sc=${`cal:${mode}`}>
      ${!loaded && html`<p class="none">Reading the calendars…</p>`}
      ${body}
      ${truncated && html`<p class="note">The hub listed only the first 500 entries of this month.</p>`}
    </div>`;
}

/** The parts of a local datetime value. @param {string} local */
const split = (local) => ({ date: local.slice(0, 10), time: local.slice(11, 16) });

/** Date and time fields for an entry; `onChange` gets a change. @param {{ m: MeetingItem, ro: boolean, onChange: (c: UpdateMeetingRequest, msg: string) => void }} p */
function WhenFields({ m, ro, onChange }) {
  const start = split(localInput(m.start));
  const end = split(localInput(m.end));
  const zone = deviceZone();
  /** @param {string} date @param {string} time */
  const at = (date, time) => withOffset(`${date}T${time}`);
  if (ro) {
    return m.all_day
      ? html`${shortDate(m.start_date)}${m.end_date !== m.start_date ? ` – ${shortDate(m.end_date)}` : ""} · all day`
      : html`${shortDate(start.date)} · ${start.time} – ${end.time} <span class="faint">${dur(Math.round((Date.parse(m.end) - Date.parse(m.start)) / 60000))}</span>`;
  }
  if (m.all_day) {
    return html`
      <input type="date" class="field" id="meeting-date" value=${m.start_date}
        onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ date: e.currentTarget.value }, `Moved to ${shortDate(e.currentTarget.value)}`)} />
      <span class="faint">to</span>
      <input type="date" class="field" id="meeting-end-date" value=${m.end_date} min=${m.start_date}
        onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ end_date: e.currentTarget.value }, `Now ends ${shortDate(e.currentTarget.value)}`)} />
      <button class="mini" onClick=${() => onChange({ start: at(m.start_date, "09:00"), end: at(m.start_date, "10:00"), timezone: zone }, "Now 09:00 – 10:00")}>Set a time</button>`;
  }
  const length = Math.round((Date.parse(m.end) - Date.parse(m.start)) / 60000);
  return html`
    <input type="date" class="field" id="meeting-date" value=${start.date}
      onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ start: at(e.currentTarget.value, start.time), timezone: zone }, `Moved to ${shortDate(e.currentTarget.value)}`)} />
    <input type="time" class="field" id="meeting-start" value=${start.time}
      onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ start: at(start.date, e.currentTarget.value), timezone: zone }, `Now starts at ${e.currentTarget.value}`)} />
    <span class="faint">–</span>
    <input type="time" class="field" id="meeting-end" value=${end.time}
      onChange=${(/** @type {any} */ e) => {
        const v = e.currentTarget.value;
        if (!v) return;
        // An end before the start means the next day.
        const day = v <= start.time ? addDays(start.date, 1) : start.date;
        onChange({ end: at(day, v), timezone: zone }, `Now ends at ${v}`);
      }} />
    <span class="faint">${dur(length)}</span>
    <button class="mini" onClick=${() => onChange({ date: start.date }, "Now all day")}>All day</button>`;
}

/**
 * One entry, editable when it is writable; its tasks due that day below.
 * @param {{ m: MeetingItem, ctx: Ctx, calendars: CalendarInfo[], onClose: () => void }} p
 */
export function MeetingPane({ m, ctx, calendars, onClose }) {
  const [confirm, setConfirm] = useState(false);
  const [location, setLocation] = useState(m.location ?? "");
  useEffect(() => setLocation(m.location ?? ""), [m.ref, m.location]);
  useEffect(() => setConfirm(false), [m.ref]);
  const ro = !m.writable;
  const cal = calendars.find((c) => c.ref === m.calendar);
  const fields = cal?.fields ?? [];
  const P = m.project ? ctx.m.project(m.project) : null;
  const google = m.ref.startsWith("google:");
  const narrow = ctx.tier === "narrow";
  /** @param {UpdateMeetingRequest} change @param {string} msg */
  const update = (change, msg) => ctx.updateMeeting(m, change, msg);
  const day = m.all_day ? m.start_date : localInput(m.start).slice(0, 10);
  const due = ctx.m.shown.filter((t) => isOpen(t.status) && t.due === day && (!P || t.project === P.id));
  const saveLocation = () => {
    const v = location.trim();
    if (v === (m.location ?? "")) return;
    update(v ? { location: v } : { clear_location: true }, v ? "Place changed" : "Place removed");
  };
  const why = m.ref.startsWith("new:")
    ? "Being created…"
    : google
      ? "Atrium can't change this entry: someone else organises it, or Google shares its calendar with Atrium read-only (share it with \"Make changes to events\")."
      : "This calendar is read-only in Atrium. Change the entry in Notion.";
  return html`
    <div class="dbar">
      ${narrow && html`<button class="ib" onClick=${onClose} aria-label="Back">${ICON.back}</button>`}
      <span class="sq" style=${`--c:${pcolor(ctx.m, m.project)}`}></span><span class="grow ell">${m.calendar_name ?? "Calendar"} · ${m.account}</span>
      <${PendingTag} mark=${ctx.mark(m.ref)} />
      ${m.url && html`<button class="ib" title=${`Open in ${google ? "Google Calendar" : "Notion"}`} aria-label=${`Open in ${google ? "Google Calendar" : "Notion"}`} onClick=${() => m.url && ctx.open(m.url)}>${ICON.ext}</button>`}
      ${!narrow && html`<button class="ib" onClick=${onClose} title="Close (Esc)" aria-label="Close">${ICON.x}</button>`}
    </div>
    <div class="dscroll" data-sc=${`pane:${m.ref}`}>
      ${ro && html`<div class="callout ro">${ICON.lock}<span>${why}</span></div>`}
      ${!ro && m.repeats && html`<p class="none" style="margin:0 0 10px">${m.series ? "One occurrence of a recurring series: changes apply to this one only; the series is changed in Notion." : "This entry repeats: changes apply to this occurrence only."}</p>`}
      <${Editable} value=${m.title} ro=${ro} id="meeting-title" onSave=${(/** @type {string} */ v) => update({ title: v }, "Entry renamed")} />
      <dl class="props">
        <dt class="caps">When</dt>
        <dd class="whenrow"><${WhenFields} m=${m} ro=${ro} onChange=${update} /></dd>
        ${(m.kind || (fields.includes("kind") && !ro)) &&
        html`<dt class="caps">Kind</dt>
          <dd>${fields.includes("kind") && !ro
            ? html`<select class="field" id="meeting-kind" onChange=${(/** @type {any} */ e) => update({ kind: e.currentTarget.value }, `Kind: ${KIND[/** @type {EventKind} */ (e.currentTarget.value)]}`)}>
                ${!m.kind && html`<option value="" selected>None</option>`}
                ${KINDS.map((k) => html`<option value=${k} selected=${m.kind === k}>${KIND[k]}</option>`)}
              </select>`
            : m.kind ? KIND[m.kind] : "None"}</dd>`}
        ${(P || (fields.includes("project") && !ro)) &&
        html`<dt class="caps">Project</dt>
          <dd>${fields.includes("project") && !ro
            ? html`<select class="field" id="meeting-project" onChange=${(/** @type {any} */ e) => update(e.currentTarget.value ? { project: e.currentTarget.value } : { clear_project: true }, "Project changed")}>
                <option value="" selected=${!m.project}>None</option>
                ${ctx.m.live.map((p) => html`<option value=${p.id} selected=${m.project === p.id}>${p.name}</option>`)}
              </select>`
            : P && html`<button class="lnk" onClick=${() => ctx.openProject(P.id)}>${P.name}</button>`}</dd>`}
        ${(m.location || (fields.includes("location") && !ro)) &&
        html`<dt class="caps">Where</dt>
          <dd>${fields.includes("location") && !ro
            ? html`<input type="text" class="field" id="meeting-location" value=${location} placeholder="Room, address or link"
                onInput=${(/** @type {any} */ e) => setLocation(e.currentTarget.value)} onBlur=${saveLocation}
                onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && /** @type {HTMLElement} */ (e.currentTarget).blur()} />`
            : m.location}</dd>`}
        ${m.attendees?.length
          ? html`<dt class="caps">With</dt><dd>${m.attendees.map((a) => html`<span class="person" key=${a}>${a.startsWith("email:") ? a.slice(6) : ctx.m.person(a)}${a === ctx.m.me ? " (me)" : ""}</span>`)}</dd>`
          : null}
      </dl>
      ${!google && !m.ref.startsWith("new:") && html`<${MeetingNotes} m=${m} ro=${ro} ctx=${ctx} />`}
      ${due.length > 0 &&
      html`<section><h4 class="caps" style="margin:0 0 8px">Due that day${P ? " in this project" : ""}</h4>
        <div class="sheet">${due.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} noProject=${!!P} />`)}</div></section>`}
      ${!ro &&
      html`<div class="actions">
        ${confirm
          ? html`<button class="btn danger" id="meeting-delete-confirm" onClick=${() => ctx.deleteMeeting(m)}>Delete ${m.repeats ? "this occurrence" : google ? "from Google" : "(to Notion's trash)"}</button>
              <button class="btn quiet" onClick=${() => setConfirm(false)}>Keep it</button>`
          : html`<button class="btn quiet" id="meeting-delete" onClick=${() => setConfirm(true)}>Delete…</button>`}
      </div>`}
    </div>
    <div class="dfoot"><span>${google ? "Google Calendar" : "Notion calendar"}</span><span class="grow">Edited ${ago(m.updated_at)}</span></div>`;
}

/**
 * A Notion entry's page (agenda, notes, the meeting's summary), read-only,
 * with a box that adds a point at the end of its Agenda section (ADR 0041).
 * Read again when the entry changes or its pending write finishes.
 * @param {{ m: MeetingItem, ro: boolean, ctx: Ctx }} p
 */
function MeetingNotes({ m, ro, ctx }) {
  const [body, setBody] = useState(/** @type {MeetingBody|null} */ (null));
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const [point, setPoint] = useState("");
  const pending = !!ctx.mark(m.ref);
  useEffect(() => {
    if (pending) return;
    let live = true;
    api.meetingBody(m.ref).then(
      (b) => live && (setBody(b), setError(null)),
      (e) => live && setError(message(e)),
    );
    return () => {
      live = false;
    };
  }, [m.ref, m.updated_at, pending]);
  const add = () => {
    const v = point.trim();
    if (!v) return;
    ctx.updateMeeting(m, { append_body: `- ${v}`, append_under: "Agenda" }, "Added to the agenda");
    setPoint("");
  };
  const text = body?.markdown ?? "";
  return html`<section class="notes"><h4 class="caps">Page</h4>
    ${!body
      ? html`<p class="none">${error ? `The page could not be read${ctx.offline ? " while the hub is unreachable" : ""}: ${error}` : "Reading the page…"}</p>`
      : text.trim()
        ? html`<${Markdown} md=${text} ctx=${ctx} />`
        : html`<p class="none">Nothing on the page yet.</p>`}
    ${!ro &&
    html`<div class="append"><input id="meeting-agenda" value=${point} placeholder="Add a point to the agenda…" onInput=${(/** @type {any} */ e) => setPoint(e.currentTarget.value)}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && add()} />
      <button class="btn" disabled=${!point.trim()} onClick=${add}>Add</button></div>`}
  </section>`;
}

/**
 * A title that edits in place, saved on blur or Enter.
 * @param {{ value: string, ro: boolean, id: string, onSave: (v: string) => void }} p
 */
export function Editable({ value, ro, id, onSave }) {
  const ref = useRef(/** @type {HTMLDivElement|null} */ (null));
  // The text is set here, not rendered, so typing never fights a re-render.
  useLayoutEffect(() => {
    if (ref.current && document.activeElement !== ref.current) ref.current.textContent = value;
  }, [value]);
  return html`<div class="dtitle" id=${id} ref=${ref} contenteditable=${ro ? "false" : "true"} spellcheck=${false} role="textbox" aria-label="Title"
    onBlur=${(/** @type {any} */ e) => {
      const v = (e.currentTarget.textContent ?? "").trim();
      if (v && v !== value) onSave(v);
      else e.currentTarget.textContent = value;
    }}
    onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        /** @type {HTMLElement} */ (e.currentTarget).blur();
      } else if (e.key === "Escape") {
        /** @type {HTMLElement} */ (e.currentTarget).textContent = value;
        /** @type {HTMLElement} */ (e.currentTarget).blur();
      }
    }}></div>`;
}

/** `HH:MM` of an RFC 3339 time, on this device. @param {string} at */
const hm = (at) => {
  const d = new Date(at);
  return hhmm(d.getHours() * 60 + d.getMinutes());
};

/**
 * The New entry sheet. With `note` (a meeting note, from its Goes to
 * picker or Push when nothing matched), it adds the meeting to a Notion
 * calendar with the note's summary under "AI Summary", which pushes it.
 * @param {{ calendars: CalendarInfo[], ctx: Ctx, day?: string, note?: import("../types/views").InboxItem, onClose: () => void, onAdded: (id: string, req: CreateMeetingRequest) => void }} p
 */
export function NewMeeting({ calendars, ctx, day, note, onClose, onAdded }) {
  const writable = calendars.filter((c) => c.writable && (!note || c.connector === "notion"));
  const preferred = writable.find((c) => c.ref === ctx.ui.calNew) ?? writable[0];
  const n = note?.note;
  const from = n?.started_at ? hm(n.started_at) : "10:00";
  const to = n?.started_at ? hm(new Date(Date.parse(n.started_at) + (n.minutes ?? 30) * 6e4).toISOString()) : "11:00";
  const [title, setTitle] = useState(n?.title ?? "");
  const [calendar, setCalendar] = useState(preferred?.ref ?? "");
  const [allDay, setAllDay] = useState(false);
  const [date, setDate] = useState(day ?? ctx.m.today);
  const [endDate, setEndDate] = useState(day ?? ctx.m.today);
  const [start, setStart] = useState(from);
  const [end, setEnd] = useState(to);
  const [kind, setKind] = useState(/** @type {EventKind|""} */ (note ? "meeting" : ""));
  const [project, setProject] = useState("");
  const [location, setLocation] = useState("");
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const ref = useRef(/** @type {HTMLInputElement|null} */ (null));
  useEffect(() => ref.current?.focus(), []);
  const cal = writable.find((c) => c.ref === calendar);
  const fields = cal?.fields ?? [];
  /** @param {string} v */
  const moveStart = (v) => {
    const [sh, sm] = start.split(":").map(Number);
    const [eh, em] = end.split(":").map(Number);
    const [nh, nm] = v.split(":").map(Number);
    const len = Math.max(15, eh * 60 + em - (sh * 60 + sm));
    setStart(v);
    setEnd(hhmm(Math.min(23 * 60 + 59, nh * 60 + nm + len)));
  };
  /** @param {Event} e */
  const submit = async (e) => {
    e.preventDefault();
    /** @type {CreateMeetingRequest} */
    const req = { title: title.trim(), calendar };
    if (!req.title) return;
    if (allDay) {
      req.date = date;
      if (endDate > date) req.end_date = endDate;
    } else {
      const endDay = end <= start ? addDays(date, 1) : date;
      req.start = withOffset(`${date}T${start}`);
      req.end = withOffset(`${endDay}T${end}`);
      req.timezone = deviceZone();
    }
    if (kind && fields.includes("kind")) req.kind = kind;
    if (project && fields.includes("project")) req.project = project;
    if (location.trim() && fields.includes("location")) req.location = location.trim();
    try {
      if (note) {
        await api.pushNote(note.id, { create: req });
        ctx.toast(`Added to Notion and pushed: ${short(req.title, 30)}`);
      } else {
        const id = await api.createMeeting(req);
        onAdded(id, req);
      }
      onClose();
    } catch (err) {
      setError(message(err));
    }
  };
  if (!writable.length) {
    return html`<div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && onClose()}>
      <div class="sheetbox">
        <h3 class="sh">${note ? "Add the meeting to Notion" : "New entry"}</h3>
        <span class="hint">None of your ${note ? "Notion " : ""}calendars can take new entries from this device: a calendar must be writable on the hub, and this device's token needs <code>meetings:write</code> for its account.</span>
        <div class="actions"><button class="btn" onClick=${onClose}>Close</button></div>
      </div>
    </div>`;
  }
  return html`
    <div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && (title.trim() ? ctx.toast("Tap Cancel to discard this entry.") : onClose())}>
      <form class="sheetbox" onSubmit=${submit} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Escape" && (e.stopPropagation(), onClose())}>
        <input class="ttl" id="new-meeting-title" ref=${ref} required placeholder="What is it?" value=${title} autocomplete="off" autocapitalize="sentences" enterkeyhint="done"
          onInput=${(/** @type {any} */ e) => setTitle(e.currentTarget.value)} />
        <dl class="props">
          <dt class="caps">Calendar</dt>
          <dd><select class="field" id="new-meeting-calendar" onChange=${(/** @type {any} */ e) => setCalendar(e.currentTarget.value)}>
            ${writable.map((c) => html`<option value=${c.ref} selected=${c.ref === calendar}>${c.name} · ${c.account}</option>`)}
          </select></dd>
          <dt class="caps">When</dt>
          <dd class="whenrow">
            <input type="date" class="field" id="new-meeting-date" value=${date}
              onChange=${(/** @type {any} */ e) => {
                const v = e.currentTarget.value;
                if (!v) return;
                setDate(v);
                if (endDate < v) setEndDate(v);
              }} />
            ${allDay
              ? html`<span class="faint">to</span>
                  <input type="date" class="field" id="new-meeting-end-date" value=${endDate} min=${date}
                    onChange=${(/** @type {any} */ e) => e.currentTarget.value && setEndDate(e.currentTarget.value)} />`
              : html`<input type="time" class="field" id="new-meeting-start" value=${start} onChange=${(/** @type {any} */ e) => e.currentTarget.value && moveStart(e.currentTarget.value)} />
                  <span class="faint">–</span>
                  <input type="time" class="field" id="new-meeting-end" value=${end} onChange=${(/** @type {any} */ e) => e.currentTarget.value && setEnd(e.currentTarget.value)} />`}
            <label class="checkl"><input type="checkbox" id="new-meeting-all-day" checked=${allDay}
              onChange=${(/** @type {any} */ e) => setAllDay(e.currentTarget.checked)} /> All day</label>
          </dd>
          ${fields.includes("kind") &&
          html`<dt class="caps">Kind</dt>
            <dd><select class="field" id="new-meeting-kind" onChange=${(/** @type {any} */ e) => setKind(e.currentTarget.value)}>
              <option value="" selected=${!kind}>Default</option>
              ${KINDS.map((k) => html`<option value=${k} selected=${kind === k}>${KIND[k]}</option>`)}
            </select></dd>`}
          ${fields.includes("project") &&
          html`<dt class="caps">Project</dt>
            <dd><select class="field" id="new-meeting-project" onChange=${(/** @type {any} */ e) => setProject(e.currentTarget.value)}>
              <option value="" selected=${!project}>${cal?.project ? "The calendar's" : "None"}</option>
              ${ctx.m.live.map((p) => html`<option value=${p.id} selected=${project === p.id}>${p.name}</option>`)}
            </select></dd>`}
          ${fields.includes("location") &&
          html`<dt class="caps">Where</dt>
            <dd><input type="text" class="field" id="new-meeting-location" value=${location} placeholder="Room, address or link"
              onInput=${(/** @type {any} */ e) => setLocation(e.currentTarget.value)} /></dd>`}
        </dl>
        <span class="hint">${note
          ? `${n?.meeting ? "A new Notion entry for this meeting, instead of the one it matched." : "No Notion entry matched this meeting."} It is added here, with the summary under “AI Summary”, in ${cal?.timezone ?? "the calendar's"} time.`
          : cal?.connector === "notion"
          ? `Written to Notion in ${cal.timezone} time, then copied to Google.`
          : "Written to your Google calendar. Nobody is invited."}</span>
        ${error && html`<div class="err" role="alert">${error}</div>`}
        <div class="actions">
          <span class="hint khint" style="margin:0 auto 0 0">↵ add · esc close</span>
          <button type="button" class="btn quiet" onClick=${onClose}>Cancel</button>
          <button class="btn primary" type="submit" disabled=${!title.trim() || !calendar}>${note ? "Add and push" : "Add entry"}</button>
        </div>
      </form>
    </div>`;
}

export { PMark };
