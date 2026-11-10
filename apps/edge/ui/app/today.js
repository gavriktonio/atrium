// @ts-check
// Today: today's calendar entries, your open tasks that are overdue, due
// today or due in the next seven days, and a prompt when suggestions wait
// in the Inbox.

import { html } from "../vendor/preact-htm.js";
import { daysFrom, isOpen } from "./format.js";
import { Schedule } from "./calendar.js";
import { Empty, Section } from "./parts.js";

/**
 * @typedef {import("../types/views").TodayView} TodayView
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @param {{ data: TodayView|null, ctx: Ctx, inbox: number }} p */
export function Today({ data, ctx, inbox }) {
  if (!data) return html`<${Empty} title="Nothing loaded yet">Today's tasks show up here once the hub has answered.<//>`;
  const open = data.tasks.filter((t) => isOpen(t.status));
  const due = (/** @type {(n: number) => boolean} */ f) => open.filter((t) => t.due && f(daysFrom(t.due, data.date)));
  const done = data.tasks.filter((t) => !isOpen(t.status));
  return html`
    ${inbox > 0 &&
    html`<div class="nudge">
      <span class="nudge-text"><b>${inbox} suggestion${inbox > 1 ? "s" : ""}</b> waiting for review</span>
      <button class="btn small" onClick=${() => ctx.go("inbox")}>Review</button>
    </div>`}
    ${data.note && html`<div class="note">${data.note}</div>`}
    <${Schedule} meetings=${data.meetings ?? []} ctx=${ctx} />
    <${Section} title="Overdue" tasks=${due((n) => n < 0)} ctx=${ctx} bad />
    <${Section} title="Today" tasks=${due((n) => n === 0)} ctx=${ctx} />
    <${Section} title="Next 7 days" tasks=${due((n) => n > 0)} ctx=${ctx} />
    <${Section} title="Done" tasks=${done} ctx=${ctx} />
    ${!data.tasks.length && !data.meetings?.length && html`<${Empty} title="Nothing due">No open tasks due in the next seven days, and nothing on the calendar today.<//>`}`;
}
