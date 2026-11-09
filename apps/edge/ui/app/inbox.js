// @ts-check
// The Inbox: pending suggestions from captures, meetings and agents, and
// quick adds still on their way to the hub.

import { html } from "../vendor/preact-htm.js";
import { dueLabel, PRIORITY } from "./format.js";
import { Empty, PendingTag } from "./parts.js";

/**
 * @typedef {import("../types/views").InboxView} InboxView
 * @typedef {import("../types/views").Suggestion} Suggestion
 * @typedef {import("../types/views").Mark} Mark
 * @typedef {import("../types/views").FieldGuess} FieldGuess
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** Where a suggestion came from, in words. @param {Suggestion} s */
export function originText(s) {
  const o = s.origin;
  if (o.kind === "capture") {
    const where = [o.app_name, o.window_title].filter(Boolean).join(" · ");
    return where ? `Captured from ${where}` : "Captured";
  }
  if (o.kind === "meeting") return "From a meeting";
  if (o.kind === "email") return "From an email";
  return `Proposed by ${o.client}`;
}

/** @param {string} at */
const time = (at) => new Date(at).toLocaleString(undefined, { weekday: "short", hour: "2-digit", minute: "2-digit" });

/** @param {number} c */
export const confClass = (c) => (c >= 0.8 ? "hi" : c >= 0.6 ? "mid" : "lo");

/** The guess for a field, if the hub made one. @param {Suggestion} s @param {string} field */
export const guessFor = (s, field) => s.guesses?.find((g) => g.field === field);

/** @param {{ s: Suggestion, ctx: Ctx, onAccept: (s: Suggestion) => void, onDismiss: (s: Suggestion) => void }} p */
function Card({ s, ctx, onAccept, onDismiss }) {
  const d = s.action;
  const sel = ctx.selected?.kind === "suggestion" && ctx.selected.id === s.id;
  const project = ctx.project(d.project);
  /** @param {string} label @param {string} value @param {string} field */
  const chip = (label, value, field) => {
    const g = guessFor(s, field);
    return html`<span class="g" title=${g?.reason ?? ""}>
      ${g && html`<span class=${`conf ${confClass(g.confidence)}`}></span>`}${label}: ${value}
    </span>`;
  };
  /** @param {Event} e @param {(s: Suggestion) => void} fn */
  const act = (e, fn) => {
    e.stopPropagation();
    fn(s);
  };
  return html`
    <div class=${`card${sel ? " sel" : ""}`} role="button" tabindex="0"
      onClick=${() => ctx.select({ kind: "suggestion", id: s.id })}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && ctx.select({ kind: "suggestion", id: s.id })}>
      <div class="origin">${originText(s)} · ${time(s.created_at)} <${PendingTag} mark=${ctx.mark(s.id)} /></div>
      <h4>${d.title || "Untitled"}</h4>
      <div class="guesses">
        ${project && chip("Project", project.name, "project")}
        ${d.assignees?.[0] && chip("For", ctx.person(d.assignees[0]), "assignees")}
        ${d.due && chip("Due", dueLabel(d.due, ctx.today), "due")}
        ${d.priority && chip("Priority", PRIORITY[d.priority], "priority")}
      </div>
      <div class="actions">
        <button class="btn small primary" onClick=${(/** @type {Event} */ e) => act(e, onAccept)}>Create task</button>
        <button class="btn small" onClick=${(/** @type {Event} */ e) => act(e, onDismiss)}>Dismiss</button>
      </div>
    </div>`;
}

/** @param {{ data: InboxView|null, waiting: Mark[], ctx: Ctx, onAccept: (s: Suggestion) => void, onDismiss: (s: Suggestion) => void }} p */
export function Inbox({ data, waiting, ctx, onAccept, onDismiss }) {
  return html`
    ${waiting.map(
      (m) => html`<div class="card ghost" key=${m.id}>
        <div class="origin">Quick add <${PendingTag} mark=${m} /></div>
        <h4>${m.text}</h4>
        <span class="hint">${m.state === "waiting" ? "Goes to the hub when it is reachable; the guesses follow." : "The hub is guessing the project, due date and priority…"}</span>
      </div>`,
    )}
    ${data?.suggestions.map((s) => html`<${Card} key=${s.id} s=${s} ctx=${ctx} onAccept=${onAccept} onDismiss=${onDismiss} />`)}
    ${data && !data.suggestions.length && !waiting.length &&
    html`<${Empty} title="Nothing to review">Suggestions from captures, meetings and agents show up here.<//>`}
    ${!data && html`<${Empty} title="Nothing loaded yet">Pending suggestions show up here once the hub has answered.<//>`}`;
}
