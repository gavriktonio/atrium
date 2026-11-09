// @ts-check
// One task, editable: title, status, due date, priority and people. Each
// change is its own write, shown at once and marked until the hub confirms.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { addDays, ago, PRIORITY, STATUS } from "./format.js";
import { Dot, ICON, PendingTag } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {import("../types/views").Priority} Priority
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @type {TaskStatus[]} */
const STATUSES = ["todo", "in_progress", "blocked", "done"];

/** @param {{ task: TaskItem, ctx: Ctx, onOpen: (url: string) => void }} p */
export function TaskPane({ task: t, ctx, onOpen }) {
  const [title, setTitle] = useState(t.title);
  useEffect(() => setTitle(t.title), [t.ref, t.title]);
  const ro = !t.writable;
  const project = ctx.project(t.project);
  const assignees = t.assignees ?? [];
  const candidates = ctx.peopleOf(t.project).filter((p) => !assignees.includes(p));
  /** @param {import("../types/views").UpdateTaskRequest} change */
  const update = (change) => ctx.update(t, change);
  const saveTitle = () => {
    const v = title.trim();
    if (v && v !== t.title) update({ title: v });
    else setTitle(t.title);
  };
  return html`
    <div class="dscroll">
      <div class="dtop">
        <span class="chip acct">${t.account}</span>
        <span class="grow">${project?.name ?? "No project"}</span>
        ${t.url && html`<button class="link" onClick=${() => t.url && onOpen(t.url)}>Open in Notion ↗</button>`}
      </div>
      ${ro && html`<div class="ro">${ICON.lock}<span>This task's account is read-only in Atrium. Change it in Notion.</span></div>`}
      <textarea class="title" id="task-title" rows="2" disabled=${ro} value=${title}
        onInput=${(/** @type {any} */ e) => setTitle(e.currentTarget.value)}
        onBlur=${saveTitle}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            /** @type {HTMLElement} */ (e.currentTarget).blur();
          }
        }}></textarea>
      <dl class="props">
        <dt>Status</dt>
        <dd><div class="statusseg" role="group" aria-label="Status">
          ${STATUSES.map(
            (s) => html`<button key=${s} aria-pressed=${(t.status ?? "todo") === s} disabled=${ro}
              onClick=${() => (t.status ?? "todo") !== s && update({ status: s })}>${STATUS[s]}</button>`,
          )}
        </div></dd>
        <dt>Due</dt>
        <dd>
          <input type="date" id="task-due" value=${t.due ?? ""} disabled=${ro}
            onChange=${(/** @type {any} */ e) => (e.currentTarget.value ? update({ due: e.currentTarget.value }) : update({ clear_due: true }))} />
          <button class="mini" disabled=${ro} onClick=${() => update({ due: ctx.today })}>Today</button>
          <button class="mini" disabled=${ro} onClick=${() => update({ due: addDays(ctx.today, 1) })}>Tomorrow</button>
          <button class="mini" disabled=${ro} onClick=${() => update({ due: addDays(ctx.today, 7) })}>Next week</button>
          ${t.due && html`<button class="mini" disabled=${ro} onClick=${() => update({ clear_due: true })}>Clear</button>`}
        </dd>
        <dt>Priority</dt>
        <dd>
          <select id="task-priority" disabled=${ro}
            onChange=${(/** @type {any} */ e) => update({ priority: /** @type {Priority} */ (e.currentTarget.value) })}>
            ${!t.priority && html`<option value="" selected>None</option>`}
            ${Object.entries(PRIORITY).map(([v, l]) => html`<option value=${v} selected=${t.priority === v}>${l}</option>`)}
          </select>
        </dd>
        <dt>Project</dt>
        <dd>${project ? html`<${Dot} id=${project.id} /> ${project.name}` : t.project ?? "None"}</dd>
        <dt>People</dt>
        <dd>
          ${assignees.map(
            (a) => html`<span class="person" key=${a}>${ctx.person(a)}
              ${!ro && html`<button aria-label=${`Remove ${ctx.person(a)}`} onClick=${() => update({ assignees: assignees.filter((x) => x !== a) })}>×</button>`}
            </span>`,
          )}
          ${!ro && candidates.length > 0 &&
          html`<select id="task-add-person" value=""
            onChange=${(/** @type {any} */ e) => e.currentTarget.value && update({ assignees: [...assignees, e.currentTarget.value] })}>
            <option value="">Add…</option>
            ${candidates.map((p) => html`<option value=${p}>${ctx.person(p)}</option>`)}
          </select>`}
          ${!assignees.length && ro && "Nobody"}
        </dd>
      </dl>
      <div><${PendingTag} mark=${ctx.mark(t.ref)} /></div>
    </div>
    <div class="dfoot"><span>Edited ${ago(t.updated_at)}</span><code title="The task's ref">${t.ref}</code></div>`;
}
