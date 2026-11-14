// @ts-check
// Today, the Briefing: a summary strip (the next entry, what is due, what
// is in progress, the Inbox), then the day as a timeline beside the task
// sections; stacked, with the day as a short list, where two columns would
// cut the titles. Mine / Others / Everyone picks whose tasks.

import { html } from "../vendor/preact-htm.js";
import { DayList, meetingsOn, isBack, Timeline, visible } from "./calendar.js";
import { addDays, clock, daysFrom, dom, dow, dur, isOpen, longDate, lw, MO, pl, rank, word, WDL } from "./format.js";
import { isBlocked } from "./blockers.js";
import { SORT } from "./model.js";
import { GroupHead, Head, None, ScopeSeg, Section, TaskRow } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./model.js").Scope} Scope
 */

/** Today's sections, as Settings lists them. */
export const SECTIONS = [
  ["tOver", "Overdue"],
  ["tToday", "Due today"],
  ["tProg", "In progress"],
  ["tWeek", "Next 7 days"],
  ["tNext", "Up next", "To-do tasks with high or urgent priority and no date."],
  ["tBlocked", "Waiting", "Tasks that wait for another task, or whose status says they wait."],
  ["tDone", "Done today"],
];

/**
 * @param {{ ctx: Ctx, scope: Scope, setScope: (s: Scope) => void, meetings: MeetingItem[], later: MeetingItem[],
 *   inbox: number, loaded: boolean, stack: boolean, calendar: boolean, note?: string|null, truncated: boolean }} p
 */
export function Today({ ctx, scope, setScope, meetings, later, inbox, loaded, stack, calendar, note, truncated }) {
  const { m } = ctx;
  const today = m.today;
  const ts = m.shown.filter((t) => m.scopeOk(t, scope));
  const hideMe = scope === "mine";
  const fresh = m.every.filter((t) => ctx.fresh.includes(t.ref));
  // A task finished here goes straight to Done today.
  const open = ts.filter((t) => isOpen(t.status) && !ctx.fresh.includes(t.ref));
  const cur = ctx.cur;
  const overdue = open.filter((t) => t.due && t.due < today).sort(SORT.due);
  const dueToday = open.filter((t) => t.due === today).sort(SORT.pri);
  const week = open.filter((t) => t.due && t.due > today && t.due <= addDays(today, 7)).sort(SORT.due);
  const dated = new Set([...overdue, ...dueToday, ...week]);
  const inprog = open.filter((t) => cur(t) === "in_progress" && !dated.has(t)).sort(SORT.pri);
  const next = open.filter((t) => cur(t) === "todo" && !t.blocked && !t.due && rank(t.priority) <= 1).sort(SORT.pri);
  const blocked = open.filter((t) => isBlocked(t) && !dated.has(t));
  const done = ts
    .filter((t) => !isOpen(t.status) && (ctx.kept.has(t.ref) || isToday(t.updated_at)))
    .sort(SORT.upd);
  // The numbers count what is still to do.
  const nDue = dueToday.filter((t) => isOpen(t.status)).length;
  const nOver = overdue.filter((t) => isOpen(t.status)).length;
  const allIn = open.filter((t) => t.status === "in_progress").length;
  const allBlocked = open.filter(isBlocked).length;
  const list = visible(ctx, meetings);
  const day = meetingsOn(list, today);
  const timed = day.filter((x) => !x.all_day);
  const left = timed.filter((x) => Date.parse(x.start) > Date.now() && !isBack(ctx, x));
  const nextM = left[0];
  const allday = day.filter((x) => x.all_day);
  const soon = visible(ctx, later);
  const nextDays = [1, 2, 3].map((n) => addDays(today, n)).filter((d) => meetingsOn(soon, d).length).slice(0, 2);
  const who = scope === "mine" ? "" : scope === "others" ? " for the others" : " for everyone";
  const lede = calendar
    ? `${word(left.length)} ${pl(left.length, "entry", "entries")} left on the calendar, ${nDue ? `${lw(nDue)} ${pl(nDue, "thing")} due` : "nothing due"}${who}${nOver ? `, ${lw(nOver)} overdue` : ""}.`
    : `${nDue ? `${word(nDue)} ${pl(nDue, "thing")} due` : "Nothing due"}${who}${nOver ? `, ${lw(nOver)} overdue` : ""}.`;
  const lim = ctx.ui.sectionRows === "All" ? 1e9 : +(ctx.ui.sectionRows ?? 5) || 5;
  /** @param {string} key */
  const on = (key) => ctx.ui[key] !== false;
  const mins = nextM ? Math.max(0, Math.round((Date.parse(nextM.start) - Date.now()) / 60000)) : 0;
  const nextDaysEl = nextDays.map(
    (d) => html`<div class="aday" key=${d}><div class="caps" style="margin-bottom:6px">${daysFrom(d, today) === 1 ? "Tomorrow" : WDL[dow(d)]} · ${dom(d)} ${MO[+d.slice(5, 7) - 1]}</div>
      <${DayList} ctx=${ctx} list=${soon} day=${d} /></div>`,
  );
  return html`
    <${Head} title=${longDate(today)} lede=${loaded ? lede : "Reading your day…"} tools=${html`<${ScopeSeg} value=${scope} onChange=${setScope} />`} />
    <div class="vbody" data-sc="today">
      ${note && html`<p class="note">${note}</p>`}
      <div class="strip" style="--n:3">
        <button class="cell wide" disabled=${!nextM} onClick=${() => nextM && ctx.select({ kind: "meeting", ref: nextM.ref })}>
          <span class="caps">Next</span>
          ${nextM
            ? html`<span class="big">${clock(nextM.start)} · ${nextM.title}</span>
                <span class="sub"><b>in ${dur(mins)}</b> · ${nextM.project ? m.project(nextM.project).name : nextM.calendar_name ?? ""}${nextM.attendees?.length ? ` · ${nextM.attendees.length} people` : ""}</span>`
            : html`<span class="big">${calendar ? "Nothing else today" : "No calendars"}</span><span class="sub">${calendar ? "The calendar is clear." : "This device may not read calendars."}</span>`}
        </button>
        <button class="cell" onClick=${() => jump(ctx, { due: true, scope })}><span class="caps">Due today</span><span class="num">${nDue}</span>
          <span class=${`sub${nOver ? " bad" : ""}`}>${nOver ? `+${nOver} overdue` : "nothing overdue"}</span></button>
        <button class="cell" onClick=${() => jump(ctx, { s: "in_progress", scope })}><span class="caps">In progress</span><span class="num">${allIn}</span>
          <span class="sub">${allBlocked ? `${allBlocked} waiting` : "none waiting"}</span></button>
        <button class="cell" onClick=${() => ctx.go("inbox")}><span class="caps">Inbox</span><span class="num">${inbox}</span><span class="sub">to review</span></button>
      </div>
      <div class=${`brief${stack ? " stack" : ""}`}>
        <div>
          <div class="h2">The day <small>${timed.length} ${pl(timed.length, "entry", "entries")}</small><button class="lnk" onClick=${() => ctx.go("calendar")}>Week</button></div>
          ${allday.length > 0 && !stack &&
          html`<div class="allday">${allday.map((x) => html`<button key=${x.ref} class="adchip" style=${`--c:var(--p${x.project ? m.project(x.project).color : "cal"})`}
              onClick=${() => ctx.select({ kind: "meeting", ref: x.ref })}>${x.title} <small>${x.start_date === x.end_date ? "" : `until ${x.end_date.slice(8)} ${MO[+x.end_date.slice(5, 7) - 1]}`}</small></button>`)}</div>`}
          ${stack ? (day.length ? html`<${DayList} ctx=${ctx} list=${list} day=${today} />` : html`<${None}>${calendar ? "Nothing on the calendar." : "No calendar entries on this device."}<//>`) : html`<${Timeline} ctx=${ctx} list=${list} day=${today} />`}
          ${!stack && nextDaysEl}
        </div>
        <div>
          ${fresh.length > 0 &&
          html`<${GroupHead} label="Just added" n=${fresh.length} /><div class="sheet" style="margin-bottom:6px">${fresh.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} />`)}</div>`}
          ${on("tOver") && html`<${Section} id="t:over" label="Overdue" tasks=${overdue} ctx=${ctx} bad hideMe=${hideMe} />`}
          ${on("tToday") && html`<${Section} id="t:today" label="Due today" tasks=${dueToday} ctx=${ctx} hideMe=${hideMe} />`}
          ${on("tProg") && html`<${Section} id="t:prog" label=${inprog.length < allIn ? "Also in progress" : "In progress"} tasks=${inprog} ctx=${ctx} lim=${lim} hideMe=${hideMe} />`}
          ${on("tWeek") && html`<${Section} id="t:week" label="Next 7 days" tasks=${week} ctx=${ctx} hideMe=${hideMe} />`}
          ${on("tNext") && html`<${Section} id="t:next" label="Up next · high priority" tasks=${next} ctx=${ctx} lim=${lim} hideMe=${hideMe} />`}
          ${on("tBlocked") && html`<${Section} id="t:blocked" label="Waiting" tasks=${blocked} ctx=${ctx} bad section="blocked" hideMe=${hideMe} />`}
          ${on("tDone") && html`<${Section} id="t:done" label="Done today" tasks=${done} ctx=${ctx} hideMe=${hideMe} />`}
          ${loaded && !open.length && !fresh.length && html`<${None}>Nothing open here.<//>`}
          ${truncated && html`<p class="note">Some open tasks could not be read: the hub lists at most 200 at a time.</p>`}
          ${stack && nextDaysEl}
        </div>
      </div>
    </div>`;
}

/** Whether an instant falls on the device's today. @param {string} at */
const isToday = (at) => new Date(at).toDateString() === new Date().toDateString();

/** A summary cell opens the Tasks list with the same rule as its number. @param {Ctx} ctx @param {{ s?: string, due?: boolean, scope: Scope }} o */
function jump(ctx, { s, due, scope }) {
  ctx.setList("tasks", {
    who: new Set(), p: new Set(), q: "", d14: false,
    s: new Set(s ? [s] : []),
    due: new Set(due ? ["today", "overdue"] : []),
    scope,
  });
  ctx.go("tasks");
}
