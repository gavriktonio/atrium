// @ts-check
// Pieces every view uses: the task row, avatars, project dots, the pending
// marks, and the context object the views get from main.js.

import { html } from "../vendor/preact-htm.js";
import { dueClass, dueLabel, hue, initials, isOpen } from "./format.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").ProjectInfo} ProjectInfo
 * @typedef {import("../types/views").Mark} Mark
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {"today"|"calendar"|"inbox"|"projects"|"settings"} Tab
 * @typedef {{ kind: "task", ref: string } | { kind: "suggestion", id: string } | { kind: "meeting", ref: string }} Selected
 * @typedef {{
 *   today: string,
 *   wide: boolean,
 *   me: string|null,
 *   person: (id: string) => string,
 *   project: (id: string|null|undefined) => ProjectInfo|undefined,
 *   projects: () => ProjectInfo[],
 *   peopleOf: (project: string|null|undefined) => string[],
 *   mark: (target: string) => Mark|undefined,
 *   selected: Selected|null,
 *   select: (s: Selected|null) => void,
 *   openProject: (id: string) => void,
 *   go: (tab: Tab) => void,
 *   update: (task: TaskItem, change: UpdateTaskRequest) => void,
 *   updateMeeting: (m: MeetingItem, change: UpdateMeetingRequest) => void,
 *   deleteMeeting: (m: MeetingItem) => void,
 *   toast: (text: string, bad?: boolean) => void,
 * }} Ctx
 */

export const ICON = {
  today: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><rect x="3.5" y="5" width="17" height="15" rx="2.5"/><path d="M3.5 9.5h17M8 3v4M16 3v4"/><circle cx="12" cy="14.5" r="1.6" fill="currentColor"/></svg>`,
  calendar: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><rect x="3.5" y="5" width="17" height="15" rx="2.5"/><path d="M3.5 9.5h17M8 3v4M16 3v4M7.5 13h3M13.5 13h3M7.5 16.5h3"/></svg>`,
  inbox: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="M4 13.5 6.5 5h11l2.5 8.5V19H4z"/><path d="M4 13.5h4.5l1.2 2.2h4.6l1.2-2.2H20"/></svg>`,
  projects: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="M3.5 7.5V18a1.5 1.5 0 0 0 1.5 1.5h14a1.5 1.5 0 0 0 1.5-1.5V9A1.5 1.5 0 0 0 19 7.5h-7L10 5H5a1.5 1.5 0 0 0-1.5 1.5z"/></svg>`,
  settings: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="M5 12a7 7 0 0 1 14 0M8.5 12a3.5 3.5 0 0 1 7 0"/><circle cx="12" cy="12" r="1.2" fill="currentColor"/><path d="M12 13.5V19"/></svg>`,
  add: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>`,
  lock: html`<svg class="lock" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" aria-label="Read-only"><rect x="3" y="7" width="10" height="7" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/></svg>`,
  back: html`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M15 5l-7 7 7 7"/></svg>`,
};

/** @param {{ id: string|null|undefined, size?: number }} p */
export const Dot = ({ id, size }) =>
  html`<span class="pdot" style=${`--c: var(--c${id ? hue(id) : 0})${size ? `; width: ${size}px; height: ${size}px` : ""}`}></span>`;

/** @param {{ ids: string[], ctx: Ctx }} p */
export const Avatars = ({ ids, ctx }) =>
  ids.length
    ? html`<span class="av">${ids.map(
        (id) => html`<i class=${id === ctx.me ? "me" : ""} title=${ctx.person(id)}>${initials(ctx.person(id))}</i>`,
      )}</span>`
    : null;

/** The "Saving" / "Waiting" mark of a pending write. @param {{ mark: Mark|undefined }} p */
export function PendingTag({ mark }) {
  if (!mark) return null;
  if (mark.state === "waiting") return html`<span class="state waiting" title="Sends when the hub is back">◷ Waiting</span>`;
  return html`<span class="state" title=${mark.state === "saving" ? "The hub is writing it to Notion" : "Sending"}><span class="spin"></span>Saving</span>`;
}

/** @param {{ priority: string|null|undefined }} p */
export const PriorityChip = ({ priority }) =>
  priority === "urgent"
    ? html`<span class="chip urgent">Urgent</span>`
    : priority === "high"
      ? html`<span class="chip high">High</span>`
      : null;

/** @param {{ task: TaskItem, ctx: Ctx, showProject?: boolean }} p */
export function TaskRow({ task: t, ctx, showProject = true }) {
  const project = ctx.project(t.project);
  const done = !isOpen(t.status);
  const sel = ctx.selected?.kind === "task" && ctx.selected.ref === t.ref;
  /** @param {Event} e */
  const tick = (e) => {
    e.stopPropagation();
    ctx.update(t, { status: done ? "todo" : "done" });
  };
  return html`
    <div class=${`row${sel ? " sel" : ""}${done ? " done" : ""}`} role="button" tabindex="0"
      onClick=${() => ctx.select({ kind: "task", ref: t.ref })}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && ctx.select({ kind: "task", ref: t.ref })}>
      <button class=${`check ${t.status ?? "todo"}`} onClick=${tick} disabled=${!t.writable}
        aria-label=${done ? "Mark not done" : "Mark done"}></button>
      <div class="row-main">
        <div class="row-title">${t.title}</div>
        <div class="row-meta">
          ${showProject && (project ? html`<span><${Dot} id=${project.id} /> ${project.name}</span>` : t.project ? html`<span>${t.project}</span>` : null)}
          ${t.due && html`<span class=${`due ${dueClass(t.due, ctx.today)}`}>${dueLabel(t.due, ctx.today)}</span>`}
          ${t.status === "blocked" && html`<span class="due over">Blocked</span>`}
          <${Avatars} ids=${t.assignees ?? []} ctx=${ctx} />
        </div>
      </div>
      <div class="row-end">
        <${PendingTag} mark=${ctx.mark(t.ref)} />
        ${!t.writable && ICON.lock}
        <${PriorityChip} priority=${t.priority} />
      </div>
    </div>`;
}

/** A list section with a count. @param {{ title: string, tasks: TaskItem[], ctx: Ctx, bad?: boolean, showProject?: boolean }} p */
export const Section = ({ title, tasks, ctx, bad, showProject }) =>
  tasks.length
    ? html`<div class=${`sec${bad ? " bad" : ""}`}>${title} <span class="n">${tasks.length}</span></div>
        ${tasks.map((t) => html`<${TaskRow} key=${t.ref} task=${t} ctx=${ctx} showProject=${showProject} />`)}`
    : null;

/** @param {{ title: string, children?: unknown }} p */
export const Empty = ({ title, children }) => html`<div class="placeholder"><b>${title}</b><span>${children}</span></div>`;
