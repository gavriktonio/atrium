// @ts-check
// One suggestion, as an editable draft: the hub's guesses come pre-filled
// with how sure it was, and "Create task" accepts the draft as edited.

import { html, useState } from "../vendor/preact-htm.js";
import { PRIORITY } from "./format.js";
import { confClass, guessFor, originText } from "./inbox.js";

/**
 * @typedef {import("../types/views").Suggestion} Suggestion
 * @typedef {import("../types/views").TaskDraft} TaskDraft
 * @typedef {import("../types/views").FormOptions} FormOptions
 * @typedef {import("../types/views").ContainerRef} ContainerRef
 * @typedef {import("../types/views").Priority} Priority
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @param {ContainerRef|null|undefined} c */
const targetKey = (c) => (c ? `${c.connector}:${c.account}:${c.container_id}` : "");

/** The draft to accept: the suggestion's, without its `action` tag. @param {Suggestion} s @returns {TaskDraft} */
export function draftOf(s) {
  const { action: _tag, ...draft } = s.action;
  return { ...draft, assignees: draft.assignees ?? [] };
}

/** @param {{ s: Suggestion, ctx: Ctx, options: FormOptions|null, onAccept: (s: Suggestion, d: TaskDraft) => void, onDismiss: (s: Suggestion) => void }} p */
export function SuggestionPane({ s, ctx, options, onAccept, onDismiss }) {
  const [draft, setDraft] = useState(() => draftOf(s));
  const [edited, setEdited] = useState(/** @type {Set<string>} */ (new Set()));
  /** @param {string} field @param {Partial<TaskDraft>} change */
  const set = (field, change) => {
    setDraft({ ...draft, ...change });
    setEdited(new Set([...edited, field]));
  };
  /** @param {string} field */
  const tag = (field) => {
    if (edited.has(field)) return html`<span class="gtag ed">edited</span>`;
    const g = guessFor(s, field);
    return g ? html`<span class=${`gtag ${confClass(g.confidence)}`} title=${g.reason ?? ""}>${Math.round(g.confidence * 100)}% sure</span>` : null;
  };
  const projects = options?.projects ?? [];
  const project = projects.find((p) => p.id === draft.project);
  const all = options?.targets ?? [];
  // A project's own databases, or every writable one without a project.
  const targets = project ? all.filter((t) => project.targets.some((c) => targetKey(c) === targetKey(t.target))) : all;
  const people = project?.people ?? options?.people.map((p) => p.id) ?? [];
  const o = s.origin;
  return html`
    <div class="dscroll">
      <div class="dtop"><span class="grow">${originText(s)}</span></div>
      ${o.kind === "capture" && o.selection &&
      html`<div class="quote">${o.context_before ? `…${o.context_before.slice(-160)}` : ""}<mark>${o.selection}</mark>${o.context_after ? `${o.context_after.slice(0, 160)}…` : ""}</div>`}
      <textarea class="title" id="sugg-title" rows="2" value=${draft.title}
        onInput=${(/** @type {any} */ e) => set("title", { title: e.currentTarget.value })}></textarea>
      <dl class="props">
        <dt>Project</dt>
        <dd>
          <select id="sugg-project" onChange=${(/** @type {any} */ e) => {
            const p = projects.find((p) => p.id === e.currentTarget.value);
            set("project", { project: p?.id ?? null, target: p?.targets[0] ?? draft.target ?? null });
          }}>
            <option value="" selected=${!draft.project}>No project</option>
            ${projects.map((p) => html`<option value=${p.id} selected=${p.id === draft.project}>${p.name}</option>`)}
          </select>
          ${tag("project")}
        </dd>
        <dt>Database</dt>
        <dd>
          <select id="sugg-target" onChange=${(/** @type {any} */ e) => {
            const t = targets.find((t) => targetKey(t.target) === e.currentTarget.value);
            set("target", { target: t?.target ?? null });
          }}>
            ${!draft.target && html`<option value="" selected>Choose a database</option>`}
            ${targets.map((t) => html`<option value=${targetKey(t.target)} selected=${targetKey(t.target) === targetKey(draft.target)}>${t.project ? `${t.project} · ${t.name}` : `${t.name} (${t.target.account})`}</option>`)}
          </select>
          ${tag("target")}
        </dd>
        <dt>For</dt>
        <dd>
          <select id="sugg-assignee" onChange=${(/** @type {any} */ e) => set("assignees", { assignees: e.currentTarget.value ? [e.currentTarget.value] : [] })}>
            <option value="" selected=${!draft.assignees.length}>Unassigned</option>
            ${people.map((p) => html`<option value=${p} selected=${draft.assignees[0] === p}>${ctx.person(p)}</option>`)}
          </select>
          ${tag("assignees")}
        </dd>
        <dt>Due</dt>
        <dd>
          <input type="date" id="sugg-due" value=${draft.due ?? ""} onChange=${(/** @type {any} */ e) => set("due", { due: e.currentTarget.value || null })} />
          ${tag("due")}
        </dd>
        <dt>Priority</dt>
        <dd>
          <select id="sugg-priority" onChange=${(/** @type {any} */ e) => set("priority", { priority: /** @type {Priority} */ (e.currentTarget.value) || null })}>
            <option value="" selected=${!draft.priority}>None</option>
            ${Object.entries(PRIORITY).map(([v, l]) => html`<option value=${v} selected=${draft.priority === v}>${l}</option>`)}
          </select>
          ${tag("priority")}
        </dd>
      </dl>
      <div class="actions">
        <button class="btn primary" disabled=${!draft.title.trim()} onClick=${() => onAccept(s, { ...draft, title: draft.title.trim() })}>Create task</button>
        <button class="btn" onClick=${() => onDismiss(s)}>Dismiss</button>
      </div>
    </div>`;
}
