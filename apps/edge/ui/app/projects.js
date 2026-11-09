// @ts-check
// Projects: the list with open and overdue counts, and one project's tasks
// by status with background from its Notion pages.

import { html } from "../vendor/preact-htm.js";
import { Avatars, Dot, Empty, Section } from "./parts.js";

/**
 * @typedef {import("../types/views").ProjectsView} ProjectsView
 * @typedef {import("../types/views").ProjectView} ProjectView
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @param {{ data: ProjectsView|null, ctx: Ctx }} p */
export function Projects({ data, ctx }) {
  if (!data) return html`<${Empty} title="Nothing loaded yet">Your projects show up here once the hub has answered.<//>`;
  if (!data.projects.length) return html`<${Empty} title="No projects">The hub has no projects in its registry yet.<//>`;
  return html`
    ${data.projects.map((p) => {
      const c = data.counts.find((c) => c.project === p.id);
      const readOnly = p.databases.length > 0 && p.databases.every((db) => !data.databases.find((d) => d.ref === db)?.writable);
      return html`<div class="prow" key=${p.id} role="button" tabindex="0" onClick=${() => ctx.openProject(p.id)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && ctx.openProject(p.id)}>
        <${Dot} id=${p.id} size=${10} />
        <div class="grow">
          <span class="name">${p.name}</span>
          <span class="meta">
            ${c?.open ?? 0} open
            ${c?.overdue ? html` · <span class="due over">${c.overdue} overdue</span>` : null}
            ${p.account ? ` · ${p.account}` : ""}${readOnly ? " · read-only" : ""}
          </span>
        </div>
        <${Avatars} ids=${p.people} ctx=${ctx} />
      </div>`;
    })}
    ${data.truncated && html`<div class="note">Counts cover the first 200 open tasks.</div>`}`;
}

/** @param {{ data: ProjectView|null, ctx: Ctx }} p */
export function Project({ data, ctx }) {
  if (!data) return html`<${Empty} title="Loading">This project's tasks show up here once the hub has answered.<//>`;
  const by = (/** @type {string} */ s) => data.tasks.filter((t) => (t.status ?? "todo") === s);
  return html`
    <${Section} title="In progress" tasks=${by("in_progress")} ctx=${ctx} showProject=${false} />
    <${Section} title="To do" tasks=${by("todo")} ctx=${ctx} showProject=${false} />
    <${Section} title="Blocked" tasks=${by("blocked")} ctx=${ctx} bad showProject=${false} />
    <${Section} title="Done" tasks=${[...by("done"), ...by("cancelled")]} ctx=${ctx} showProject=${false} />
    ${!data.tasks.length && html`<${Empty} title="No open tasks">Nothing is open in this project.<//>`}
    ${data.truncated && html`<div class="note">Showing the first 200 tasks.</div>`}
    ${data.background.length > 0 &&
    html`<div class="sec">Background from Notion</div>
      ${data.background.map(
        (h) => html`<div class="kb" key=${h.url ?? h.title + h.heading}>
          <b>${h.title}${h.heading ? ` · ${h.heading}` : ""}</b>
          <span>${h.snippet}</span>
        </div>`,
      )}`}`;
}
