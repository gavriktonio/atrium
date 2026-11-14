// @ts-check
// One project's page: counts that open their list, who has what (or what
// is up next), what is coming up on the calendar, background from its Notion pages, then its
// tasks as a list or a board. And the Projects screen on the phone.

import { html } from "../vendor/preact-htm.js";
import { isOpen, lw, pl, word } from "./format.js";
import { AgendaRow, visible } from "./calendar.js";
import { editedWithin, ListOrBoard, ModeSeg, newList, Toolbar } from "./tasks.js";
import { byTodo, SORT } from "./model.js";
import { Avatars, chainOf, Head, ICON, None, PMark, rootsOf, TaskRow } from "./parts.js";
import { isBlocked } from "./blockers.js";
import { isParent } from "./sizes.js";

/**
 * @typedef {import("../types/views").ProjectView} ProjectView
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @param {{ ctx: Ctx, id: string, data: ProjectView|null, meetings: MeetingItem[] }} p */
export function Project({ ctx, id, data, meetings }) {
  const { m } = ctx;
  const P = m.project(id);
  const ts = m.every.filter((t) => t.project === id);
  const open = ts.filter((t) => isOpen(t.status));
  const n = (/** @type {(t: import("../types/views").TaskItem) => boolean} */ f) => open.filter(f).length;
  const done14 = ts.filter((t) => !isOpen(t.status) && editedWithin(t, 14));
  const hasPeople = P.people.length > 0;
  const unassigned = hasPeople ? n((t) => !(t.assignees ?? []).length) : 0;
  const flagged = open.filter((t) => m.flags.has(t.ref) && !ctx.relevant.has(t.ref)).length;
  // Parent tasks that are not a subtask of another task here.
  const parents = open.filter((t) => isParent(t) && !chainOf(m, t).some((a) => a.project === id));
  const L = ctx.lists.project;
  // The first to-dos as the list has them: Next, then by priority.
  const upNext = rootsOf(m, open.filter((t) => t.status === "todo" && !isBlocked(t))).sort(byTodo(SORT.pri)).slice(0, 5);
  const lede = `${word(open.length)} open: ${lw(n((t) => t.status === "in_progress"))} in progress, ${lw(n(isBlocked))} waiting${unassigned ? `, ${lw(unassigned)} with nobody on them` : ""}.`;
  const load = [...new Set(open.flatMap((t) => t.assignees ?? []))]
    .map((p) => ({ id: p, open: n((t) => (t.assignees ?? []).includes(p)), prog: n((t) => (t.assignees ?? []).includes(p) && t.status === "in_progress") }))
    .sort((a, b) => b.open - a.open);
  if (unassigned) load.push({ id: "-", open: unassigned, prog: n((t) => !(t.assignees ?? []).length && t.status === "in_progress") });
  const max = Math.max(1, ...load.map((p) => p.open));
  const now = Date.now();
  const upcoming = visible(ctx, meetings)
    .filter((x) => x.project === id && Date.parse(x.end) > now)
    .sort((a, b) => (a.start < b.start ? -1 : 1))
    .slice(0, 4);
  const group = ctx.prefs.groups.find((g) => g.id === P.group);
  /** The cells count everyone's tasks; the list they open does the same. @param {string} s */
  const cell = (s) => {
    const base = { scope: /** @type {const} */ ("all"), mode: /** @type {const} */ ("list"), group: L.group, sort: L.sort };
    if (s === "done") ctx.setList("project", newList({ ...base, s: new Set(["done", "cancelled"]), d14: true }));
    else if (s) ctx.setList("project", newList({ ...base, s: new Set([s]) }));
    else ctx.setList("project", newList({ ...base, s: new Set(["todo", "in_progress", "blocked"]) }));
  };
  /** @param {string} p */
  const who = (p) => {
    const w = new Set(L.who);
    w.has(p) ? w.delete(p) : w.add(p);
    ctx.setList("project", { who: w });
  };
  const crumb = html`<div class="crumb"><${PMark} m=${m} id=${id} /><span class="caps">${P.account}${group ? ` · ${group.name}` : ""}</span>
    ${P.alias && html`<span class="faint small">${P.full} in Notion</span>`}</div>`;
  const notion = data?.background.find((h) => h.url)?.url;
  const tools = html`<${ModeSeg} ctx=${ctx} list="project" />${notion && html`<button class="btn quiet" onClick=${() => ctx.open(notion)}>${ICON.ext}Notion</button>`}`;
  return html`<${Head} title=${P.name} lede=${lede} tools=${tools} crumb=${crumb} />
    <div class="vbody" data-sc=${`project:${id}`}>
      <div class="strip even" style="--n:5">
        <button class="cell" onClick=${() => cell("")}><span class="caps">Open</span><span class="num">${open.length}</span><span class="sub">${n((t) => t.status === "todo")} to do</span></button>
        <button class="cell" onClick=${() => cell("in_progress")}><span class="caps">In progress</span><span class="num">${n((t) => t.status === "in_progress")}</span>
          <span class=${`sub${n(isBlocked) ? " bad" : ""}`}>${n(isBlocked)} blocked</span></button>
        <button class="cell" onClick=${() => cell("")} title="Open tasks with subtasks; each folds open in the list"><span class="caps">Parent tasks</span><span class="num">${parents.length}</span>
          <span class="sub">${parents.filter((t) => t.status === "in_progress").length} in progress</span></button>
        <button class="cell" onClick=${() => cell("done")}><span class="caps">Done</span><span class="num">${done14.length}</span><span class="sub">in the last 14 days</span></button>
        <button class="cell" onClick=${() => { ctx.setFocus("project", id, true); ctx.go("review"); }}><span class="caps">Needs a look</span><span class="num">${flagged}</span><span class="sub">stale, idle or unassigned</span></button>
      </div>
      <div class="over2">
        <div>
          ${load.length
            ? html`<div class="h2">Who has what <small>click a name to filter</small></div>
              <div class="load">${load.map((p) => html`<button key=${p.id} class=${L.who.has(p.id) ? "on" : ""} onClick=${() => who(p.id)}>
                  ${p.id === "-" ? html`<span class="av"><i>?</i></span>` : html`<${Avatars} ids=${[p.id]} m=${m} />`}
                  <span class="nm">${p.id === "-" ? "Nobody" : `${m.first(p.id)}${p.id === m.me ? " (me)" : ""}`}</span>
                  <span class="bar"><i style=${`width:${(p.prog / max) * 100}%`}></i><u style=${`width:${((p.open - p.prog) / max) * 100}%`}></u></span>
                  <span class="ct">${p.open}</span></button>`)}</div>
              <div class="legend"><span><i></i>in progress</span><span><i class="l"></i>open</span></div>`
            : html`<div class="h2">Up next</div>
              ${upNext.length ? html`<div class="sheet">${upNext.map((t) => html`<${TaskRow} key=${t.ref} t=${t} ctx=${ctx} noProject />`)}</div>` : html`<${None}>Nothing to do here.<//>`}`}
        </div>
        <div>
          <div class="h2">Coming up</div>
          ${upcoming.length
            ? upcoming.map((x) => html`<${AgendaRow} key=${x.ref} ctx=${ctx} m=${x} day=${x.all_day ? x.start_date : x.start.slice(0, 10)} wide />`)
            : html`<${None}>No calendar entries for this project in the next weeks.<//>`}
          ${data && data.background.length > 0 &&
          html`<div class="h2" style="margin-top:20px">Background <small>from the project's Notion pages</small></div>
            ${data.background.map((h) => html`<div class="kb" key=${(h.url ?? "") + h.title + (h.heading ?? "")}><b>${h.title}${h.heading ? ` · ${h.heading}` : ""}</b><span>${h.snippet}</span></div>`)}`}
        </div>
      </div>
      <${Toolbar} ctx=${ctx} list="project" base=${ts} people=${hasPeople} />
      <${ListOrBoard} ctx=${ctx} list="project" base=${ts} project=${id} />
      ${data?.truncated && html`<p class="note">This project has more than 200 open tasks; the hub listed the first 200.</p>`}
    </div>`;
}

/** The phone's Projects tab: Review, the projects by account and group, Settings. @param {{ ctx: Ctx }} p */
export function Projects({ ctx }) {
  const { m } = ctx;
  const open = m.every.filter((t) => isOpen(t.status));
  const flagged = m.shown.filter((t) => isOpen(t.status) && m.flags.has(t.ref) && !ctx.relevant.has(t.ref)).length;
  /** @param {import("./model.js").Project} P */
  const row = (P) => html`<button key=${P.id} class=${`prow${m.inFocus(P.id) ? "" : " dim"}`} style=${`--c:var(--p${P.color})`} onClick=${() => ctx.openProject(P.id)}>
    <${PMark} m=${m} id=${P.id} /><span class="grow"><b>${P.name}</b><br /><span>${open.filter((t) => t.project === P.id).length} open · ${open.filter((t) => t.project === P.id && t.status === "in_progress").length} in progress</span></span>
    <${Avatars} ids=${P.people.slice(0, 3)} m=${m} /></button>`;
  return html`<${Head} title="Projects" lede=${`${word(m.live.length)} ${pl(m.live.length, "project")} in ${lw(m.tree.length)} ${pl(m.tree.length, "account")}.`} />
    <div class="vbody" data-sc="projects">
      <button class="attn" style="margin:0 0 6px;border:0;width:100%;text-align:left" onClick=${() => ctx.go("review")}>${ICON.review}<span class="grow"><b>Review</b> · ${flagged} ${pl(flagged, "task")} need a look</span>${ICON.right}</button>
      ${m.tree.map((a) => html`<div key=${a.account}>
        <div class="gh caps">${a.account}<span class="rule"></span></div>
        ${a.groups.filter((g) => g.projects.length).map((g) => html`<div key=${g.id}><div class="psub caps">${g.name}</div><div class="sheet">${g.projects.map(row)}</div></div>`)}
        ${a.projects.length > 0 && html`<div class="sheet" style="margin-top:10px">${a.projects.map(row)}</div>`}
      </div>`)}
      <button class="attn" style="margin:18px 0 0;border:1px solid var(--line);background:none;width:100%;text-align:left" onClick=${() => ctx.go("settings")}>${ICON.settings}<span class="grow"><b>Settings</b></span>${ICON.right}</button>
    </div>`;
}
