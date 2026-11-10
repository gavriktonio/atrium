// @ts-check
// The Inbox: suggestions from captures, meetings and agents, with the
// hub's guesses as chips you can change, and quick adds still on their
// way. With one selected, Enter creates the task and E dismisses it. Its
// pane edits the same draft.

import { html } from "../vendor/preact-htm.js";
import { dueLabel, PRIORITY, word, pl } from "./format.js";
import { Editable } from "./calendar.js";
import { Avatars, Head, ICON, None, PendingTag, pcolor, PMark, PriBars } from "./parts.js";

/**
 * @typedef {import("../types/views").InboxView} InboxView
 * @typedef {import("../types/views").Suggestion} Suggestion
 * @typedef {import("../types/views").TaskDraft} TaskDraft
 * @typedef {import("../types/views").Mark} Mark
 * @typedef {import("../types/views").FieldGuess} FieldGuess
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./menu.js").Draft} Draft
 */

/** The draft to accept: the suggestion's, without its `action` tag. @param {Suggestion} s @returns {TaskDraft} */
export function draftOf(s) {
  const { action: _tag, ...draft } = s.action;
  return { ...draft, assignees: draft.assignees ?? [] };
}

/** Where a suggestion came from: an icon and words. @param {Suggestion} s @returns {[unknown, string]} */
export function originOf(s) {
  const o = s.origin;
  if (o.kind === "capture") {
    const where = [o.app_name, o.window_title].filter(Boolean).join(" · ");
    return [ICON.capture, where ? `Captured from ${where}` : "Captured"];
  }
  if (o.kind === "meeting") return [ICON.meeting, "From a meeting"];
  if (o.kind === "email") return [ICON.mail, "From an email"];
  return [ICON.agent, `Proposed by ${o.client}`];
}

/** @param {string} at */
const when = (at) => {
  const d = new Date(at);
  const today = new Date().toDateString() === d.toDateString();
  return today ? `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}` : d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
};

/** @param {number} c */
export const confClass = (c) => (c >= 0.8 ? "hi" : c >= 0.6 ? "mid" : "");

/** The guess for a field, if the hub made one. @param {Suggestion} s @param {string} field */
export const guessFor = (s, field) => s.guesses?.find((g) => g.field === field);

/** The captured text, with what was selected marked. @param {{ s: Suggestion }} p */
export function Quote({ s }) {
  const o = s.origin;
  if (o.kind !== "capture" || !o.selection) return null;
  return html`<div class="quote">${o.context_before ? `…${o.context_before.slice(-160)}` : ""}<mark>${o.selection}</mark>${o.context_after ? `${o.context_after.slice(0, 160)}…` : ""}</div>`;
}

/**
 * The draft of a suggestion as the menus edit it.
 * @param {Ctx & { drafts: Map<string, TaskDraft>, setDraft: (id: string, d: TaskDraft, field: string) => void }} ctx @param {Suggestion} s
 */
export function draftCtl(ctx, s) {
  const d = ctx.drafts.get(s.id) ?? draftOf(s);
  /** @type {Draft} */
  const value = { project: d.project ?? null, due: d.due ?? null, priority: d.priority ?? null, assignees: d.assignees ?? [] };
  return {
    d,
    value,
    /** @param {Partial<Draft>} c */
    set: (c) => {
      const next = { ...d, ...c };
      if (c.project !== undefined) {
        const p = ctx.m.project(c.project);
        const db = p.databases[0];
        const parts = db?.split(":") ?? [];
        next.target = parts.length >= 3 ? { connector: parts[0], account: parts[1], container_id: parts.slice(2).join(":") } : d.target;
        if (!c.assignees) next.assignees = (d.assignees ?? []).filter((a) => p.people.includes(a));
      }
      ctx.setDraft(s.id, next, Object.keys(c)[0]);
    },
  };
}

/**
 * @typedef {Ctx & { drafts: Map<string, TaskDraft>, edited: Map<string, Set<string>>, setDraft: (id: string, d: TaskDraft, field: string) => void,
 *   accept: (s: Suggestion) => void, dismiss: (s: Suggestion) => void }} InboxCtx
 */

/** One suggestion as a card. @param {{ s: Suggestion, ctx: InboxCtx }} p */
function Card({ s, ctx }) {
  const { m } = ctx;
  const ctl = draftCtl(ctx, s);
  const d = ctl.d;
  const sel = ctx.sel?.kind === "suggestion" && ctx.sel.id === s.id;
  const [ic, text] = originOf(s);
  const edited = ctx.edited.get(s.id) ?? new Set();
  /** @param {string} field @param {string} kind @param {string} lab @param {unknown} val */
  const chip = (field, kind, lab, val) => {
    const g = guessFor(s, field);
    return html`<button class="g" title=${`${g?.reason ? `${g.reason}. ` : ""}Click to change.`}
        onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), draft: ctl }); }}>
      ${g && html`<span class=${`conf ${edited.has(field) ? "hi" : confClass(g.confidence)}`}></span>`}<span class="lab">${lab}</span>${val}</button>`;
  };
  /** @param {Event} e @param {(s: Suggestion) => void} fn */
  const act = (e, fn) => {
    e.stopPropagation();
    fn(s);
  };
  return html`
    <div class=${`scard${sel ? " sel" : ""}`} style=${`--c:${pcolor(m, d.project)}`} role="button" tabindex="0" data-row=${`sugg:${s.id}`}
      onClick=${() => ctx.select({ kind: "suggestion", id: s.id })}>
      <div class="origin">${ic}${text} · ${when(s.created_at)} <${PendingTag} mark=${ctx.mark(s.id)} /></div>
      <h3>${d.title || "Untitled"}</h3>
      <${Quote} s=${s} />
      <div class="guesses">
        ${chip("project", "t-pr", "Project", d.project ? m.project(d.project).name : "None")}
        ${(d.assignees?.length || m.project(d.project).people.length > 0) && chip("assignees", "t-who", "For", d.assignees?.length ? `${m.first(d.assignees[0])}${d.assignees[0] === m.me ? " (me)" : ""}` : "Nobody")}
        ${chip("due", "t-due", "Due", d.due ? dueLabel(d.due, m.today) : "No date")}
        ${chip("priority", "t-pri", "Priority", PRIORITY[d.priority ?? "none"])}
      </div>
      <div class="actions">
        <button class="btn primary" onClick=${(/** @type {Event} */ e) => act(e, ctx.accept)}>Create task</button>
        <button class="btn quiet" onClick=${(/** @type {Event} */ e) => act(e, ctx.dismiss)}>Dismiss</button>
      </div>
    </div>`;
}

/** @param {{ data: InboxView|null, waiting: Mark[], ctx: InboxCtx }} p */
export function Inbox({ data, waiting, ctx }) {
  const ss = (data?.suggestions ?? []).filter((s) => !s.action.project || ctx.m.inFocus(s.action.project, s.action.target?.account ?? ""));
  const hidden = (data?.suggestions.length ?? 0) - ss.length;
  const narrow = ctx.tier === "narrow";
  const lede = !data
    ? "Reading the Inbox…"
    : ss.length
      ? `${word(ss.length)} ${pl(ss.length, "suggestion")} to review.${narrow ? "" : " With one open: ↵ creates the task, E dismisses it, J and K move."}`
      : "Nothing to review.";
  return html`<${Head} title="Inbox" lede=${lede} />
    <div class="vbody" data-sc="inbox"><div class="scards">
      ${waiting.map(
        (w) => html`<div class="scard ghost" key=${w.id}>
          <div class="origin"><span class="saving"><i></i></span>Quick add · ${w.state === "waiting" ? "waiting for the hub" : "just now"}</div>
          <h3>${w.text}</h3>
          <div class="origin">${w.state === "waiting" ? "Kept on this device; it goes to the hub when it is back, and the guesses follow." : "The hub is guessing the project, the date and the priority."}</div>
        </div>`,
      )}
      ${ss.map((s) => html`<${Card} key=${s.id} s=${s} ctx=${ctx} />`)}
      ${data && !ss.length && !waiting.length && html`<${None}>Suggestions from captures, meetings and agents show up here.<//>`}
      ${hidden > 0 && html`<p class="none">${hidden} more outside the project filter.</p>`}
    </div></div>`;
}

/** One suggestion, as an editable draft with how sure the hub was. @param {{ s: Suggestion, ctx: InboxCtx, onClose: () => void }} p */
export function SuggestionPane({ s, ctx, onClose }) {
  const { m } = ctx;
  const ctl = draftCtl(ctx, s);
  const d = ctl.d;
  const [ic, text] = originOf(s);
  const narrow = ctx.tier === "narrow";
  const edited = ctx.edited.get(s.id) ?? new Set();
  /** @param {string} field */
  const tag = (field) => {
    if (edited.has(field)) return html`<span class="gtag hi">edited</span>`;
    const g = guessFor(s, field);
    return g ? html`<span class=${`gtag ${confClass(g.confidence)}`} title=${g.reason ?? ""}>${Math.round(g.confidence * 100)}%${g.reason ? ` · ${g.reason}` : ""}</span>` : null;
  };
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), draft: ctl });
  const P = m.project(d.project);
  return html`
    <div class="dbar">
      ${narrow && html`<button class="ib" onClick=${onClose} aria-label="Back">${ICON.back}</button>`}
      <span class="origin grow">${ic}${text}</span>
      ${!narrow && html`<button class="ib" onClick=${onClose} title="Close (Esc)" aria-label="Close">${ICON.x}</button>`}
    </div>
    <div class="dscroll" data-sc=${`pane:${s.id}`}>
      <${Quote} s=${s} />
      <${Editable} value=${d.title} ro=${false} id="sugg-title" onSave=${(/** @type {string} */ v) => ctx.setDraft(s.id, { ...d, title: v }, "title")} />
      <dl class="props">
        <dt class="caps">Project</dt>
        <dd><button class="pill" id="sugg-project" onClick=${menu("t-pr")}><${PMark} m=${m} id=${d.project} />${d.project ? P.name : "Choose a project"}${ICON.down}</button>${tag("project")}</dd>
        <dt class="caps">For</dt>
        <dd>
          ${(d.assignees ?? []).map((a) => html`<span class="person" key=${a}><${Avatars} ids=${[a]} m=${m} />${m.first(a)}${a === m.me ? " (me)" : ""}</span>`)}
          ${P.people.length
            ? html`<button class="pill ghost" onClick=${menu("t-who")}>${d.assignees?.length ? "Change" : "Assign"}${ICON.down}</button>`
            : html`<span class="faint">${d.project ? "Yours: no people field" : "—"}</span>`}
          ${tag("assignees")}
        </dd>
        <dt class="caps">Due</dt>
        <dd><button class=${`pill${d.due ? "" : " ghost"}`} onClick=${menu("t-due")}>${d.due ? dueLabel(d.due, m.today) : "No date"}${ICON.down}</button>${tag("due")}</dd>
        <dt class="caps">Priority</dt>
        <dd><button class=${`pill${d.priority ? "" : " ghost"}`} onClick=${menu("t-pri")}><${PriBars} p=${d.priority} />${PRIORITY[d.priority ?? "none"]}${ICON.down}</button>${tag("priority")}</dd>
      </dl>
      <div class="actions">
        <button class="btn primary" disabled=${!d.title.trim()} onClick=${() => ctx.accept(s)}>Create task</button>
        <button class="btn quiet" onClick=${() => ctx.dismiss(s)}>Dismiss</button>
        ${!narrow && html`<span class="hint">↵ create · E dismiss</span>`}
      </div>
    </div>`;
}
