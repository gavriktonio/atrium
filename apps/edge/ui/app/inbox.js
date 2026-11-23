// @ts-check
// The Inbox (ADR 0030): one thing to decide per item, grouped by where it
// came from, each group folding. A suggestion is one action (a new task, a
// change to a task, a new calendar event) with Accept, Hand off and
// Dismiss; a meeting note has Push to Notion and Process, two steps ticked
// once done, and Process again once processed. Snoozed items sit in a
// folded section at the bottom and don't count, and so do the meeting notes
// done in the last two weeks, to process again. With one selected: ↵ accepts, H hands off, E dismisses, S snoozes.
// The pane edits what Accept writes.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { dueLabel, PRIORITY, STATUS, word, pl, short, toRfc } from "./format.js";
import { Editable } from "./calendar.js";
import { plainText } from "./blocks.js";
import { Markdown } from "./notes.js";
import { Avatars, Head, ICON, None, PendingTag, pcolor, PMark, PriBars } from "./parts.js";

/**
 * @typedef {import("../types/views").InboxView} InboxView
 * @typedef {import("../types/views").InboxItem} InboxItem
 * @typedef {import("../types/views").InboxAction} InboxAction
 * @typedef {import("../types/views").TaskDraft} TaskDraft
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").Mark} Mark
 * @typedef {import("../types/views").FieldGuess} FieldGuess
 * @typedef {import("../types/views").SkippedEmail} SkippedEmail
 * @typedef {import("../types/views").FeedbackReason} FeedbackReason
 * @typedef {import("../types/views").FeedbackRequest} FeedbackRequest
 * @typedef {import("../types/views").EmailView} EmailView
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./menu.js").Draft} Draft
 */

/** The task draft of an item that creates one, without its `action` tag. @param {InboxItem} s @returns {TaskDraft} */
export function draftOf(s) {
  const a = s.action;
  if (a?.action !== "create_task") return { title: s.title, assignees: [] };
  const { action: _tag, ...draft } = a;
  return { ...draft, assignees: draft.assignees ?? [] };
}

/** What an item is, as its tag says. @param {InboxItem} s */
export function kindOf(s) {
  switch (s.action?.action) {
    case "create_task":
      return "New task";
    case "update_task":
      return "Change task";
    case "create_event":
      return "New calendar event";
    default:
      return "Meeting note";
  }
}

/**
 * The meeting note an item came from, when the Inbox has it: ready, or
 * done in the last two weeks.
 * @param {InboxItem[]} items @param {InboxItem} s @returns {InboxItem|undefined}
 */
export function noteOf(items, s) {
  if (s.kind === "meeting_note") return s;
  if (s.source.kind !== "meeting") return undefined;
  return items.find((x) => x.kind === "meeting_note" && x.source_key === s.source_key);
}

/** Where an item came from: an icon and words. @param {InboxItem} s @param {InboxItem} [note] its meeting note @returns {[unknown, string]} */
export function originOf(s, note) {
  const o = s.source;
  if (o.kind === "capture") {
    const where = [o.app_name, o.window_title].filter(Boolean).join(" · ");
    return [ICON.capture, where ? `Captured from ${where}` : "Captured"];
  }
  if (o.kind === "meeting") {
    const n = s.note ?? note?.note;
    return [ICON.meeting, n ? `Meeting note · ${n.title}` : "From a meeting note"];
  }
  if (o.kind === "email") return [ICON.mail, `Email${o.subject ? ` · ${o.subject}` : ""}${o.from ? ` · ${o.from}` : ""}`];
  return [ICON.agent, `Proposed by ${o.client}`];
}

/** @param {string} at */
const when = (at) => {
  const d = new Date(at);
  const today = new Date().toDateString() === d.toDateString();
  return today ? `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}` : d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
};

/** An RFC 3339 time as words: "Mon 17 Nov, 09:00". @param {string|null|undefined} at */
export const timeWords = (at) =>
  at ? new Date(at).toLocaleString(undefined, { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" }) : "No time";

/** @param {number} c */
export const confClass = (c) => (c >= 0.8 ? "hi" : c >= 0.6 ? "mid" : "");

/** The guess for a field, if the hub made one. @param {InboxItem} s @param {string} field */
export const guessFor = (s, field) => s.guesses?.find((g) => g.field === field);

/** Snoozed now. @param {InboxItem} s */
export const isSnoozed = (s) => !!s.snoozed_until && Date.parse(s.snoozed_until) > Date.now();

/** The project an item is about, for its colour and the project filter. @param {Ctx} ctx @param {InboxItem} s @returns {string|null} */
function projectOf(ctx, s) {
  const a = s.action;
  if (a?.action === "create_task") return a.project ?? null;
  if (a?.action === "update_task") return a.change.project ?? ctx.m.task(a.task)?.project ?? null;
  if (a?.action === "create_event") return a.project ?? null;
  return null;
}

/** Whether the project filter shows an item. @param {Ctx} ctx @param {InboxItem} s */
export function shown(ctx, s) {
  const p = projectOf(ctx, s);
  return !p || ctx.m.inFocus(p, s.account ?? "");
}

/**
 * `body` split around the passages in `marks` (matched ignoring spacing
 * and case), for highlighting: odd entries are the matches.
 * @param {string} body @param {string[]} marks @returns {string[]}
 */
export function splitMarks(body, marks) {
  const words = marks
    .map((m) => m.trim().split(/\s+/).filter(Boolean).map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")))
    .filter((w) => w.length);
  if (!words.length) return [body];
  return body.split(new RegExp(`(${words.map((w) => w.join("\\s+")).join("|")})`, "i"));
}

/**
 * An item's email in full under "Where it came from", the passage that
 * asked for it highlighted and scrolled to. Until it loads, or when it
 * can't (an old Gmail body dropped, a phone without `messages:read`),
 * the item's own excerpt.
 * @param {{ s: InboxItem, ctx: Ctx }} p
 */
function EmailSource({ s, ctx }) {
  const o = /** @type {Extract<InboxItem["source"], { kind: "email" }>} */ (s.source);
  const [mail, setMail] = useState(/** @type {EmailView|null} */ (null));
  const [err, setErr] = useState(/** @type {string|null} */ (null));
  useEffect(() => {
    setMail(null);
    setErr(null);
    api.email(o.account ?? "", o.message_id, s.title, o.excerpt ?? null).then(setMail, (e) => setErr(message(e)));
  }, [s.id]);
  const parts = mail?.body ? splitMarks(mail.body, mail.highlights) : null;
  const found = !!parts && parts.length > 1;
  return html`<div class="src">
    <div class="origin">${ICON.mail}<b>${mail?.from ?? o.from ?? "An email"}</b>${(mail?.subject || o.subject) ? ` · ${mail?.subject || o.subject}` : ""}</div>
    ${mail && (mail.to.length > 0 || mail.cc.length > 0) && html`<div class="faint small">To ${mail.to.join(", ")}${mail.cc.length ? ` · Cc ${mail.cc.join(", ")}` : ""}${mail.received_at ? ` · ${when(mail.received_at)}` : ""}</div>`}
    ${(!found || !parts) && html`<${Quote} s=${s} />`}
    ${parts
      ? html`<div class="mailbody" ref=${(/** @type {HTMLElement|null} */ el) => {
          const m = el?.querySelector("mark");
          if (m && el && !el.dataset.sc) {
            el.dataset.sc = "1";
            el.scrollTop = Math.max(0, /** @type {HTMLElement} */ (m).offsetTop - el.offsetTop - 40);
          }
        }}>${parts.map((p, i) => (i % 2 ? html`<mark>${p}</mark>` : p))}</div>`
      : mail
        ? html`<div class="faint small">${mail.body === null ? "The email's text isn't kept any more." : ""}</div>`
        : err
          ? html`<div class="faint small">The whole email can't be shown: ${err}</div>`
          : html`<div class="faint small">Loading the email…</div>`}
    ${o.link && html`<button class="lnk" onClick=${() => ctx.open(/** @type {string} */ (o.link))}>Open the email</button>`}
  </div>`;
}

/** Marks the block of a rendered summary where `passage` starts (ignoring spacing, case and Markdown). @param {HTMLElement} el @param {string} passage */
function markPassage(el, passage) {
  const norm = (/** @type {string} */ t) => t.replace(/[*_`#>]/g, "").replace(/\s+/g, " ").trim().toLowerCase();
  const want = norm(passage).slice(0, 80);
  if (!want) return;
  const hit = [...el.querySelectorAll("p, .li, .mh, summary")].find((b) => norm(b.textContent ?? "").includes(want));
  hit?.classList.add("hit");
}

/**
 * The meeting note an item came from, under "Where it came from": its
 * title, which opens the note, the passage the item comes from, and the
 * whole summary folded, that passage marked in it. Without the note (done
 * over two weeks ago) only the passage shows; without a passage (an older
 * item), the task's text.
 * @param {{ s: InboxItem, note: InboxItem|undefined, ctx: Ctx }} p
 */
function NoteSource({ s, note, ctx }) {
  const o = /** @type {Extract<InboxItem["source"], { kind: "meeting" }>} */ (s.source);
  const n = note?.note;
  const a = s.action;
  const body = a?.action === "create_task" ? a.body : null;
  const url = note?.steps?.pushed_at ? n?.meeting_url : null;
  return html`<div class="src">
    <div class="origin">${ICON.meeting}${note
      ? html`<button class="lnk" title="Open the note" onClick=${() => ctx.select({ kind: "suggestion", id: note.id })}><b>${n?.title ?? note.title}</b></button>`
      : html`<b>A meeting note</b>`}${n?.started_at ? ` · ${timeWords(n.started_at)}` : ""}</div>
    ${o.excerpt ? html`<${Quote} s=${s} />` : body ? html`<div class="quote">${short(body, 400)}</div>` : null}
    ${n?.summary && html`<details class="nsum" onToggle=${(/** @type {any} */ e) => e.currentTarget.open && e.currentTarget.querySelector(".hit")?.scrollIntoView({ block: "nearest" })}>
      <summary class="lnk">The whole summary</summary>
      <div ref=${(/** @type {HTMLElement|null} */ el) => el && o.excerpt && !el.querySelector(".hit") && markPassage(el, o.excerpt)}><${Markdown} md=${n.summary} ctx=${ctx} /></div>
    </details>`}
    ${url && html`<button class="lnk" onClick=${() => ctx.open(/** @type {string} */ (url))}>Open in Notion</button>`}
  </div>`;
}

/** The captured, emailed or noted text, with what asks for the action marked. @param {{ s: InboxItem }} p */
export function Quote({ s }) {
  const o = s.source;
  if ((o.kind === "email" || o.kind === "meeting") && o.excerpt) return html`<div class="quote"><mark>${o.excerpt}</mark></div>`;
  if (o.kind !== "capture" || !o.selection) return null;
  return html`<div class="quote">${o.context_before ? `…${o.context_before.slice(-160)}` : ""}<mark>${o.selection}</mark>${o.context_after ? `${o.context_after.slice(0, 160)}…` : ""}</div>`;
}

/**
 * The edits to an item's action, as the field menus change them: a task
 * draft for a new task, the new values for a change. Kept per item until
 * it is decided.
 * @typedef {Ctx & { drafts: Map<string, InboxAction>, edited: Map<string, Set<string>>, setDraft: (id: string, a: InboxAction, field: string) => void,
 *   accept: (s: InboxItem) => void, dismiss: (s: InboxItem) => void, snooze: (s: InboxItem, at: HTMLElement) => void,
 *   wake: (s: InboxItem) => void, handoffItem?: (s: InboxItem) => void, step: (s: InboxItem, step: "push"|"process") => void, meetings?: import("../types/views").MeetingItem[],
 *   noteTo: Map<string, string>, setNoteTo: (id: string, to: string) => void, addNoteEntry: (s: InboxItem) => void,
 *   calName?: (ref: string) => string }} InboxCtx
 */

/** The action Accept writes: the edited one, or the item's own. @param {InboxCtx} ctx @param {InboxItem} s @returns {InboxAction|null} */
export const actionOf = (ctx, s) => ctx.drafts.get(s.id) ?? s.action ?? null;

/**
 * A new task's draft as the menus edit it.
 * @param {InboxCtx} ctx @param {InboxItem} s
 */
export function draftCtl(ctx, s) {
  const a = actionOf(ctx, s);
  const d = a?.action === "create_task" ? (({ action: _t, ...x }) => ({ ...x, assignees: x.assignees ?? [] }))(a) : draftOf(s);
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
        if (!c.assignees) next.assignees = (d.assignees ?? []).filter((x) => p.people.includes(x));
      }
      ctx.setDraft(s.id, { ...next, title: next.title ?? s.title, action: "create_task" }, Object.keys(c)[0]);
    },
  };
}

/**
 * A change's new values as the menus edit them, over the task as it is.
 * @param {InboxCtx} ctx @param {InboxItem} s
 */
export function changeCtl(ctx, s) {
  const a = actionOf(ctx, s);
  const task = a?.action === "update_task" ? a.task : "";
  const change = a?.action === "update_task" ? a.change : {};
  const t = ctx.m.task(task);
  /** @type {Draft} */
  const value = {
    project: t?.project ?? null,
    due: change.clear_due ? null : change.due ?? t?.due ?? null,
    priority: change.priority ?? t?.priority ?? null,
    assignees: change.assignees ?? t?.assignees ?? [],
  };
  return {
    t,
    change,
    value,
    /** @param {Partial<Draft>} c */
    set: (c) => {
      /** @type {UpdateTaskRequest} */
      const next = { ...change };
      if (c.due !== undefined) {
        if (c.due) Object.assign(next, { due: c.due, clear_due: false });
        else Object.assign(next, { due: undefined, clear_due: true });
      }
      if (c.priority !== undefined) next.priority = c.priority ?? undefined;
      if (c.assignees !== undefined) next.assignees = c.assignees;
      ctx.setDraft(s.id, { action: "update_task", task, change: next }, Object.keys(c)[0]);
    },
  };
}

/** What a change does, field by field: [label, before, after]. @param {Ctx} ctx @param {InboxAction|null} a @returns {[string, string, string][]} */
export function diffOf(ctx, a) {
  if (a?.action !== "update_task") return [];
  const { m } = ctx;
  const t = m.task(a.task);
  const c = a.change;
  /** @type {[string, string, string][]} */
  const out = [];
  if (c.title) out.push(["Title", t?.title ?? "—", c.title]);
  if (c.status) out.push(["Status", t?.status ? STATUS[t.status] : "—", STATUS[c.status]]);
  if (c.status_option) out.push(["Status", t?.status_option ?? "—", c.status_option]);
  if (c.priority) out.push(["Priority", PRIORITY[t?.priority ?? "none"], PRIORITY[c.priority]]);
  if (c.due) out.push(["Due", t?.due ? dueLabel(t.due, m.today) : "No date", dueLabel(c.due, m.today)]);
  if (c.clear_due) out.push(["Due", t?.due ? dueLabel(t.due, m.today) : "No date", "No date"]);
  if (c.assignees) out.push(["For", (t?.assignees ?? []).map((x) => m.first(x)).join(", ") || "Nobody", c.assignees.map((x) => m.first(x)).join(", ") || "Nobody"]);
  if (c.project) out.push(["Project", m.project(t?.project ?? null).name, m.project(c.project).name]);
  if (c.size !== undefined) out.push(["Size", t?.size ?? "—", c.size ?? "—"]);
  if (c.append_body) out.push(["Notes", "", `+ ${short(c.append_body, 60)}`]);
  if (c.body) out.push(["Notes", "", "replaced"]);
  return out;
}

/** The buttons of an item. @param {{ s: InboxItem, ctx: InboxCtx, keys?: boolean }} p */
function Actions({ s, ctx, keys }) {
  /** @param {(s: InboxItem) => void} fn */
  const act = (fn) => (/** @type {Event} */ e) => {
    e.stopPropagation();
    fn(s);
  };
  const k = (/** @type {string} */ key) => (keys ? html` <kbd>${key}</kbd>` : null);
  const snooze = isSnoozed(s)
    ? html`<button class="btn quiet" onClick=${act(ctx.wake)}>${ICON.clock}Unsnooze</button>`
    : html`<button class="btn quiet ib" title="Snooze (S)" aria-label="Snooze"
        onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); ctx.snooze(s, /** @type {HTMLElement} */ (e.currentTarget)); }}>${ICON.clock}</button>`;
  if (s.kind === "meeting_note") {
    /** @type {import("../types/views").NoteSteps} */
    const st = s.steps ?? { made: 0, pushed_at: null, processing_since: null, processed_at: null };
    const open = s.state !== "done";
    const process = (/** @type {Event} */ e) => { e.stopPropagation(); ctx.step(s, "process"); };
    // Processing again shows as processing, though it was processed before.
    const step = (/** @type {"push"|"process"} */ which, /** @type {string} */ label, /** @type {string} */ doneLabel, /** @type {boolean} */ done, /** @type {boolean} */ running, /** @type {string} */ key) =>
      running
        ? html`<span class="step run"><span class="saving"><i></i></span>Processing…</span>`
        : done
          ? html`<span class="step done"><span class="box">${ICON.check}</span>${doneLabel}</span>`
          : html`<button class="step" onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); ctx.step(s, which); }}><span class="box"></span>${label}${k(key)}</button>`;
    const left = [!st.pushed_at && "push", !st.processed_at && "process"].filter(Boolean);
    return html`<div class="actions">
      ${step("push", noteTarget(ctx, s).to === "new" ? "Add to Notion" : "Push to Notion", "Pushed to Notion", !!st.pushed_at, false, "P")}
      ${step("process", "Process", `Processed${st.made ? ` · ${st.made} ${pl(st.made, "item")}` : ""}`, !!st.processed_at, !!st.processing_since, "R")}
      ${st.processed_at && !st.processing_since && html`<button class="btn quiet" title="Have an agent read the note again, with another model if you like" onClick=${process}>${ICON.refresh}Process again${k("R")}</button>`}
      ${open && html`<button class="btn quiet" onClick=${act(ctx.dismiss)}>Dismiss${k("E")}</button>${snooze}`}
      ${open && left.length === 1 && html`<span class="hint">Leaves the Inbox once it is ${left[0] === "push" ? "pushed" : "processed"}</span>`}
    </div>`;
  }
  return html`<div class="actions">
    <button class="btn primary" onClick=${act(ctx.accept)}>Accept${k("↵")}</button>
    ${ctx.handoffItem && html`<button class="btn" onClick=${act(ctx.handoffItem)}>${ICON.hand}Hand off${k("H")}</button>`}
    <button class="btn quiet" onClick=${act(ctx.dismiss)}>Dismiss${k("E")}</button>${snooze}
  </div>`;
}

/** What an item would do, on its card. @param {{ s: InboxItem, ctx: InboxCtx }} p */
function Body({ s, ctx }) {
  const { m } = ctx;
  const a = actionOf(ctx, s);
  const edited = ctx.edited.get(s.id) ?? new Set();
  /** @param {string} field @param {string} kind @param {string} lab @param {unknown} val @param {unknown} draft */
  const chip = (field, kind, lab, val, draft) => {
    const g = guessFor(s, field);
    return html`<button class="g" title=${`${g?.reason ? `${g.reason}. ` : ""}${draft ? "Click to change." : ""}`}
        onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); if (draft) ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), draft }); }}>
      ${g && html`<span class=${`conf ${edited.has(field) ? "hi" : confClass(g.confidence)}`}></span>`}<span class="lab">${lab}</span>${val}</button>`;
  };
  if (a?.action === "create_task") {
    const ctl = draftCtl(ctx, s);
    const d = ctl.d;
    return html`<${Quote} s=${s} />
      <div class="guesses">
        ${chip("project", "t-pr", "Project", d.project ? m.project(d.project).name : "None", ctl)}
        ${(d.assignees?.length || m.project(d.project).people.length > 0) && chip("assignees", "t-who", "For", d.assignees?.length ? d.assignees.map((x) => `${m.first(x)}${x === m.me ? " (me)" : ""}`).join(", ") : "Nobody", ctl)}
        ${chip("due", "t-due", "Due", d.due ? dueLabel(d.due, m.today) : "No date", ctl)}
        ${chip("priority", "t-pri", "Priority", PRIORITY[d.priority ?? "none"], ctl)}
      </div>`;
  }
  if (a?.action === "update_task") {
    const t = m.task(a.task);
    return html`<${Quote} s=${s} />
      <div class="target"><span class="faint">Changes</span> ${t ? html`<${PMark} m=${m} id=${t.project} />${t.title}` : "a task this device doesn't have"}</div>
      <dl class="diff">${diffOf(ctx, a).map(([f, b, x]) => html`<dt>${f}</dt><dd>${b && html`<s>${b}</s> → `}<b>${x}</b></dd>`)}</dl>`;
  }
  if (a?.action === "create_event") {
    const cal = a.calendar.split(":").slice(-1)[0];
    return html`<${Quote} s=${s} />
      <div class="guesses">
        ${chip("start", "", "When", a.start ? timeWords(a.start) : a.date ?? "No time", null)}
        ${chip("calendar", "", "Calendar", ctx.calName?.(a.calendar) ?? cal, null)}
        ${a.attendees?.length ? chip("attendees", "", "With", a.attendees.map((x) => m.first(x)).join(", "), null) : null}
      </div>`;
  }
  const n = s.note;
  return html`<div class="origin">${[n?.started_at && timeWords(n.started_at), n?.minutes && `${n.minutes} min`, n?.people?.join(", ")].filter(Boolean).join(" · ")}</div>
    <div class="target"><span class="faint">${s.steps?.pushed_at ? "Pushed to" : "Goes to"}</span> <${GoesTo} s=${s} ctx=${ctx} /></div>
    ${n?.summary && html`<div class="summary">${preview(n.summary)}</div>`}`;
}

/** A summary's text without headings or Markdown, for the card. @param {string} md */
const preview = (md) => md.split("\n").filter((l) => l.trim() && !/^\s*#/.test(l)).map((l) => plainText(l.replace(/^\s*(?:[-*+]|\d+\.)\s+/, ""))).join(" · ");

/**
 * Where a meeting note's summary goes: the Notion entries recorded that
 * day (the one it matched first, if the views lack it), and what is
 * chosen, an entry's ref or "new" for a new calendar entry.
 * @param {InboxCtx} ctx @param {InboxItem} s
 */
export function noteTarget(ctx, s) {
  const n = s.note;
  const day = n?.started_at ? new Date(n.started_at).toDateString() : null;
  /** @type {{ ref: string, title: string, start?: string, url?: string|null }[]} */
  const list = (ctx.meetings ?? [])
    .filter((x) => x.ref.startsWith("notion:") && x.writable && !x.all_day && day && new Date(x.start).toDateString() === day)
    .sort((a, b) => Date.parse(a.start) - Date.parse(b.start))
    .map((x) => ({ ref: x.ref, title: x.title, start: x.start, url: x.url }));
  if (n?.meeting && !list.some((x) => x.ref === n.meeting)) list.unshift({ ref: n.meeting, title: n.meeting_title ?? "Its Notion entry", url: n.meeting_url });
  const to = ctx.noteTo.get(s.id) ?? n?.meeting ?? "new";
  return { list, to, entry: list.find((x) => x.ref === to) };
}

/** Where a note goes, as a picker; once pushed, where it went. A new
 * calendar entry opens the New entry sheet, to name it and choose its
 * calendar, project and kind; adding it pushes the note. @param {{ s: InboxItem, ctx: InboxCtx }} p */
function GoesTo({ s, ctx }) {
  const n = s.note;
  if (s.steps?.pushed_at) return html`<span class="target">${ICON.meeting}${n?.meeting_title ?? "its Notion entry"}</span>`;
  const { list, to, entry } = noteTarget(ctx, s);
  const pick = (/** @type {Event} */ e) => {
    e.stopPropagation();
    ctx.menu({ kind: "n-to", at: /** @type {HTMLElement} */ (e.currentTarget), options: list, value: to, set: (/** @type {string} */ v) => (v === "new" ? ctx.addNoteEntry(s) : ctx.setNoteTo(s.id, v)) });
  };
  return html`<button class=${`pill${entry ? "" : " ghost"}`} title="Choose where the summary goes" onClick=${pick}>
    ${entry ? ICON.meeting : ICON.plus}<span class="ell">${entry ? entry.title || "Untitled" : "A new calendar entry"}</span>${ICON.down}</button>`;
}

/** One item as a card. @param {{ s: InboxItem, ctx: InboxCtx }} p */
function Card({ s, ctx }) {
  const sel = ctx.sel?.kind === "suggestion" && ctx.sel.id === s.id;
  const a = actionOf(ctx, s);
  const title = a?.action === "update_task" ? `Change “${s.title}”` : a?.action === "create_task" ? a.title || s.title : s.title;
  return html`
    <div class=${`scard${sel ? " sel" : ""}`} style=${`--c:${pcolor(ctx.m, projectOf(ctx, s))}`} role="button" tabindex="0" data-row=${`sugg:${s.id}`}
      onClick=${() => ctx.select({ kind: "suggestion", id: s.id })}>
      <div class="origin"><span class=${`kind k-${s.action?.action ?? "note"}`}>${kindOf(s)}</span>
        ${isSnoozed(s) && html`<span>${ICON.clock}Until ${timeWords(s.snoozed_until)}</span>`}
        ${s.state === "done" && s.decided_at && html`<span>Done ${when(s.decided_at)}</span>`}
        ${s.returned && html`<span class="warnt">Given back: ${short(s.returned, 60)}</span>`}
        <${PendingTag} mark=${ctx.mark(s.id)} /></div>
      <h3>${title || "Untitled"}</h3>
      <${Body} s=${s} ctx=${ctx} />
      <${Actions} s=${s} ctx=${ctx} />
    </div>`;
}

/** Items grouped by source, newest source first. @param {InboxItem[]} items @returns {{ key: string, items: InboxItem[] }[]} */
export function groupsOf(items) {
  /** @type {Map<string, InboxItem[]>} */
  const by = new Map();
  for (const s of items) by.set(s.source_key, [...(by.get(s.source_key) ?? []), s]);
  // A note leads its group; what processing it made follows.
  return [...by].map(([key, xs]) => ({ key, items: [...xs].sort((a, b) => Number(b.kind === "meeting_note") - Number(a.kind === "meeting_note")) }));
}

/** A group's fold id. @param {string} key */
const foldId = (key) => `ib:${key}`;
const SNOOZED = "ib:snoozed:open";
const DONE = "ib:done:open";

/** @param {{ data: InboxView|null, waiting: Mark[], ctx: InboxCtx }} p */
export function Inbox({ data, waiting, ctx }) {
  const [filter, setFilter] = useState(/** @type {"all"|"sugg"|"note"} */ ("all"));
  const [skipped, setSkipped] = useState(/** @type {SkippedEmail[]|null} */ (null));
  const [showSkipped, setShowSkipped] = useState(false);
  useEffect(() => {
    api.skipped(1).then(setSkipped, () => setSkipped([]));
  }, [data]);
  if (showSkipped) return html`<${Skipped} ctx=${ctx} list=${skipped} onBack=${() => setShowSkipped(false)} onPromoted=${() => api.skipped(1).then(setSkipped, () => {})} />`;
  const all = (data?.items ?? []).filter((s) => shown(ctx, s));
  const hidden = (data?.items.length ?? 0) - all.length;
  const wanted = (/** @type {InboxItem} */ s) => filter === "all" || (filter === "note") === (s.kind === "meeting_note");
  const ready = all.filter((s) => !isSnoozed(s));
  const snoozed = all.filter((s) => isSnoozed(s) && wanted(s));
  const done = (data?.done ?? []).filter((s) => shown(ctx, s) && wanted(s));
  const groups = groupsOf(ready.filter(wanted));
  const narrow = ctx.tier === "narrow";
  const lede = !data
    ? "Reading the Inbox…"
    : ready.length
      ? `${word(ready.length)} ${pl(ready.length, "thing")} to decide.${narrow ? "" : " ↵ accepts, H hands off, E dismisses, S snoozes, J and K move."}`
      : "Nothing to decide.";
  const counts = { all: ready.length, sugg: ready.filter((s) => s.kind !== "meeting_note").length, note: ready.filter((s) => s.kind === "meeting_note").length };
  const chip = (/** @type {"all"|"sugg"|"note"} */ k, /** @type {string} */ l) =>
    html`<button class=${`fchip${filter === k ? " on" : ""}`} aria-pressed=${filter === k} onClick=${() => setFilter(k)}>${l} <span class="faint">${counts[k]}</span></button>`;
  const allClosed = groups.length > 0 && groups.every((g) => ctx.collapsed.has(foldId(g.key)));
  const snzOpen = ctx.collapsed.has(SNOOZED);
  const doneOpen = ctx.collapsed.has(DONE);
  return html`<${Head} title="Inbox" lede=${lede} />
    <div class="vbody" data-sc="inbox"><div class="scards">
      <div class="ibar">${chip("all", "All")}${chip("sugg", "Suggestions")}${chip("note", "Meeting notes")}
        <span class="grow"></span>
        ${groups.length > 1 && html`<button class="lnk" onClick=${() => groups.forEach((g) => (ctx.collapsed.has(foldId(g.key)) === allClosed) && ctx.toggle(foldId(g.key)))}>${allClosed ? "Unfold all" : "Fold all"}</button>`}</div>
      ${waiting.map(
        (w) => html`<div class="scard ghost" key=${w.id}>
          <div class="origin"><span class="saving"><i></i></span>Quick add · ${w.state === "waiting" ? "waiting for the hub" : "just now"}</div>
          <h3>${w.text}</h3>
          <div class="origin">${w.state === "waiting" ? "Kept on this device; it goes to the hub when it is back, and the guesses follow." : "The hub is guessing the project, the date and the priority."}</div>
        </div>`,
      )}
      ${groups.map((g) => {
        const first = g.items[0];
        const [ic, text] = originOf(first, noteOf([...(data?.items ?? []), ...(data?.done ?? [])], first));
        const closed = ctx.collapsed.has(foldId(g.key));
        const kinds = [...new Set(g.items.map(kindOf))].join(" · ");
        return html`<div class="igroup" key=${g.key}>
          <button class=${`ihead${closed ? "" : " open"}`} aria-expanded=${!closed} onClick=${() => ctx.toggle(foldId(g.key))}>
            <span class="chev">${ICON.right}</span>${ic}<b class="ell">${text}</b><span class="cnt">${g.items.length}</span>
            ${closed && html`<span class="kinds ell">${kinds}</span>`}<span class="at">${when(first.created_at)}</span></button>
          ${!closed && g.items.map((s) => html`<${Card} key=${s.id} s=${s} ctx=${ctx} />`)}
        </div>`;
      })}
      ${data && !groups.length && !waiting.length && html`<${None}>Email, meeting notes, captures and agents' proposals show up here, one decision each.<//>`}
      ${hidden > 0 && html`<p class="none">${hidden} more outside the project filter.</p>`}
      ${snoozed.length > 0 && html`<div class="igroup snz">
        <button class=${`ihead${snzOpen ? " open" : ""}`} aria-expanded=${snzOpen} onClick=${() => ctx.toggle(SNOOZED)}>
          <span class="chev">${ICON.right}</span>${ICON.clock}<b>Snoozed</b><span class="cnt">${snoozed.length}</span>
          ${!snzOpen && html`<span class="kinds ell">back ${snoozed.map((s) => timeWords(s.snoozed_until)).join(", ")}</span>`}</button>
        ${snzOpen && snoozed.map((s) => html`<${Card} key=${s.id} s=${s} ctx=${ctx} />`)}
      </div>`}
      ${done.length > 0 && html`<div class="igroup snz">
        <button class=${`ihead${doneOpen ? " open" : ""}`} aria-expanded=${doneOpen} onClick=${() => ctx.toggle(DONE)}>
          <span class="chev">${ICON.right}</span>${ICON.check}<b>Done</b><span class="cnt">${done.length}</span>
          ${!doneOpen && html`<span class="kinds ell">meeting notes of the last two weeks, to process again</span>`}</button>
        ${doneOpen && done.map((s) => html`<${Card} key=${s.id} s=${s} ctx=${ctx} />`)}
      </div>`}
      ${skipped && skipped.length > 0 && html`<p class="foot">${word(skipped.length)} ${pl(skipped.length, "email")} skipped today: nothing to do in ${skipped.length === 1 ? "it" : "them"}. <button class="lnk" onClick=${() => setShowSkipped(true)}>See the Skipped log</button></p>`}
    </div></div>`;
}

/** The Skipped log: email the classifier found nothing to do in. @param {{ ctx: InboxCtx, list: SkippedEmail[]|null, onBack: () => void, onPromoted: () => void }} p */
function Skipped({ ctx, list, onBack, onPromoted }) {
  const [days, setDays] = useState(1);
  const [rows, setRows] = useState(list);
  useEffect(() => {
    api.skipped(days).then(setRows, (e) => ctx.toast(message(e), true));
  }, [days]);
  /** @param {SkippedEmail} x */
  const promote = (x) =>
    api.promote(x.id).then(
      () => {
        ctx.toast(`In the Inbox: ${short(x.subject ?? "the email", 40)}`);
        setRows((r) => (r ?? []).map((y) => (y.id === x.id ? { ...y, promoted: "pending" } : y)));
        onPromoted();
      },
      (e) => ctx.toast(message(e), true),
    );
  return html`<${Head} title="Skipped email" lede="Email the classifier found nothing to do in. If it missed something, make an item from it." />
    <div class="vbody" data-sc="skipped"><div class="scards">
      <div class="ibar">
        <button class=${`fchip${days === 1 ? " on" : ""}`} onClick=${() => setDays(1)}>Today</button>
        <button class=${`fchip${days === 7 ? " on" : ""}`} onClick=${() => setDays(7)}>This week</button>
        <span class="grow"></span><button class="lnk" onClick=${onBack}>Back to the Inbox</button></div>
      ${!rows ? html`<p class="none">Reading…</p>` : !rows.length ? html`<${None}>Nothing was skipped.<//>` : html`<div class="skip">
        ${rows.map((x) => html`<div class=${`skrow${x.promoted ? " done" : ""}`} key=${x.id}>
          <span class="from ell">${x.from ?? x.account}</span><span class="subj ell">${x.subject ?? "(no subject)"}</span><span class="why">${x.reason}</span>
          ${x.promoted ? html`<span class="why">In the Inbox</span>` : html`<button class="btn sm" onClick=${() => promote(x)}>Make an item</button>`}
        </div>`)}</div>`}
      <p class="foot">Kept for 30 days.</p>
    </div></div>`;
}

/** One item in the pane: what Accept writes, editable, and where it came from. @param {{ s: InboxItem, items: InboxItem[], ctx: InboxCtx, onClose: () => void }} p */
export function ItemPane({ s, items, ctx, onClose }) {
  const { m } = ctx;
  const note = noteOf(items, s);
  const [ic, text] = originOf(s, note);
  const narrow = ctx.tier === "narrow";
  const edited = ctx.edited.get(s.id) ?? new Set();
  /** @param {string} field */
  const tag = (field) => {
    if (edited.has(field)) return html`<span class="gtag hi">edited</span>`;
    const g = guessFor(s, field);
    return g ? html`<span class=${`gtag ${confClass(g.confidence)}`} title=${g.reason ?? ""}>${Math.round(g.confidence * 100)}%${g.reason ? ` · ${g.reason}` : ""}</span>` : null;
  };
  /** @param {string} kind @param {unknown} draft */
  const menu = (kind, draft) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), draft });
  const a = actionOf(ctx, s);
  /** @type {unknown} */
  let form = null;
  let titleEl = html`<div class="dtitle ro">${s.title}</div>`;
  if (a?.action === "create_task") {
    const ctl = draftCtl(ctx, s);
    const d = ctl.d;
    const P = m.project(d.project);
    titleEl = html`<${Editable} value=${d.title} ro=${false} id="sugg-title" onSave=${(/** @type {string} */ v) => ctx.setDraft(s.id, { ...d, title: v, action: "create_task" }, "title")} />`;
    form = html`<div class="caps faint">The task it creates</div><dl class="props">
      <dt class="caps">Project</dt>
      <dd><button class="pill" id="sugg-project" onClick=${menu("t-pr", ctl)}><${PMark} m=${m} id=${d.project} />${d.project ? P.name : "Choose a project"}${ICON.down}</button>${tag("project")}</dd>
      <dt class="caps">For</dt>
      <dd>
        ${(d.assignees ?? []).map((x) => html`<span class="person" key=${x}><${Avatars} ids=${[x]} m=${m} />${m.first(x)}${x === m.me ? " (me)" : ""}</span>`)}
        ${P.people.length
          ? html`<button class="pill ghost" onClick=${menu("t-who", ctl)}>${d.assignees?.length ? "Change" : "Assign"}${ICON.down}</button>`
          : html`<span class="faint">${d.project ? "Yours: no people field" : "—"}</span>`}
        ${tag("assignees")}
      </dd>
      <dt class="caps">Due</dt>
      <dd><button class=${`pill${d.due ? "" : " ghost"}`} onClick=${menu("t-due", ctl)}>${d.due ? dueLabel(d.due, m.today) : "No date"}${ICON.down}</button>${tag("due")}</dd>
      <dt class="caps">Priority</dt>
      <dd><button class=${`pill${d.priority ? "" : " ghost"}`} onClick=${menu("t-pri", ctl)}><${PriBars} p=${d.priority} />${PRIORITY[d.priority ?? "none"]}${ICON.down}</button>${tag("priority")}</dd>
    </dl>`;
  } else if (a?.action === "update_task") {
    const ctl = changeCtl(ctx, s);
    const t = ctl.t;
    form = html`<div class="caps faint">The change</div>
      <div class="target">${t ? html`<button class="lnk" onClick=${() => ctx.select({ kind: "task", ref: t.ref })}><${PMark} m=${m} id=${t.project} />${t.title}</button>` : "A task this device doesn't have (it may be finished)"}</div>
      <dl class="props">
        ${diffOf(ctx, a).map(([f, b, x]) => html`<dt class="caps">${f}</dt><dd>${b && html`<s class="faint">${b}</s> → `}${f === "Due" && t
          ? html`<button class="pill" onClick=${menu("t-due", ctl)}>${x}${ICON.down}</button>`
          : f === "Priority" && t
            ? html`<button class="pill" onClick=${menu("t-pri", ctl)}>${x}${ICON.down}</button>`
            : html`<b>${x}</b>`}</dd>`)}
      </dl>`;
  } else if (a?.action === "create_event") {
    const local = a.start ? new Date(new Date(a.start).getTime() - new Date(a.start).getTimezoneOffset() * 6e4).toISOString().slice(0, 16) : "";
    /** @param {string} v */
    const setStart = (v) => {
      if (!v) return;
      const start = new Date(v);
      const len = a.start && a.end ? Date.parse(a.end) - Date.parse(a.start) : 36e5;
      ctx.setDraft(s.id, { ...a, start: toRfc(start), end: toRfc(new Date(start.getTime() + len)), date: undefined, end_date: undefined }, "start");
    };
    form = html`<div class="caps faint">The calendar event it creates</div><dl class="props">
      <dt class="caps">When</dt>
      <dd>${a.date && !a.start ? html`<span>${a.date}${a.end_date && a.end_date !== a.date ? ` – ${a.end_date}` : ""} (all day)</span>`
        : html`<input class="pill" type="datetime-local" value=${local} onChange=${(/** @type {any} */ e) => setStart(e.currentTarget.value)} />`}${tag("start")}</dd>
      <dt class="caps">Calendar</dt><dd>${ctx.calName?.(a.calendar) ?? a.calendar}</dd>
      ${a.attendees?.length ? html`<dt class="caps">With</dt><dd>${a.attendees.map((x) => m.first(x)).join(", ")} <span class="faint small">nobody is invited</span></dd>` : null}
      ${a.location ? html`<dt class="caps">Where</dt><dd>${a.location}</dd>` : null}
    </dl>`;
  } else if (s.kind === "meeting_note") {
    const n = s.note;
    const pushed = !!s.steps?.pushed_at;
    const { entry } = noteTarget(ctx, s);
    const url = pushed ? n?.meeting_url : entry?.url;
    form = html`<div class="caps faint">The Notion entry</div>
      <dl class="props">
        <dt class="caps">${pushed ? "Pushed to" : "Goes to"}</dt>
        <dd><${GoesTo} s=${s} ctx=${ctx} />${url && html`<button class="lnk" onClick=${() => ctx.open(/** @type {string} */ (url))}>Open in Notion</button>`}</dd>
        ${n?.started_at && html`<dt class="caps">Recorded</dt><dd>${timeWords(n.started_at)}${n.minutes ? ` · ${n.minutes} min` : ""}</dd>`}
        ${n?.people?.length ? html`<dt class="caps">With</dt><dd>${n.people.join(", ")}</dd>` : null}
      </dl>
      <div class="caps faint">Two things to do with it</div><div class="hist">
      <div><b>Push to Notion</b> adds the summary under “AI Summary” on the Notion entry chosen above, or adds a new entry with it. Correct the summary in OpenWhispr first: it follows here until it is pushed.</div>
      <div><b>Process</b> has an agent read the note and add one item per action it finds, under this note. <b>Process again</b> has another read it afresh, with another model if you like; its items join the earlier ones.</div>
      <div>The note leaves the Inbox when both are ticked, or when you dismiss it.</div></div>`;
  }
  const o = s.source;
  const src = o.kind === "email"
    ? html`<${EmailSource} key=${s.id} s=${s} ctx=${ctx} />`
    : s.kind === "meeting_note"
      ? html`<div class="src"><div class="origin">${ICON.meeting}<b>${s.note?.title ?? "A meeting note"}</b></div>${s.note?.summary && html`<${Markdown} md=${s.note.summary} ctx=${ctx} />`}</div>`
      : o.kind === "meeting"
        ? html`<${NoteSource} key=${s.id} s=${s} note=${note} ctx=${ctx} />`
        : o.kind === "capture"
          ? html`<div class="src"><div class="origin">${ic}${text}</div><${Quote} s=${s} />${o.url && html`<button class="lnk" onClick=${() => ctx.open(/** @type {string} */ (o.url))}>Open where it was captured</button>`}</div>`
          : html`<div class="src"><div class="origin">${ic}${text}</div>${a?.action === "create_task" && a.body ? html`<div class="quote">${short(a.body, 400)}</div>` : null}</div>`;
  const sibs = items.filter((x) => x.source_key === s.source_key);
  const where = o.kind === "email" ? "email" : o.kind === "meeting" ? "note" : o.kind === "capture" ? "capture" : "agent";
  return html`
    <div class="dbar">
      ${narrow && html`<button class="ib" onClick=${onClose} aria-label="Back">${ICON.back}</button>`}
      <span class="origin grow">${ic}${text} · ${when(s.created_at)}</span>
      ${!narrow && html`<button class="ib" onClick=${onClose} title="Close (Esc)" aria-label="Close">${ICON.x}</button>`}
    </div>
    <div class="dscroll" data-sc=${`pane:${s.id}`}>
      <div class="origin"><span class=${`kind k-${s.action?.action ?? "note"}`}>${kindOf(s)}</span>${isSnoozed(s) && html`<span>${ICON.clock}Until ${timeWords(s.snoozed_until)}</span>`}</div>
      ${titleEl}
      ${s.returned && html`<div class="err">The agent gave it back: ${s.returned}</div>`}
      <${Actions} s=${s} ctx=${ctx} keys=${!narrow} />
      ${form}
      <div class="caps faint">Where it came from</div>${src}
      ${sibs.length > 1 && html`<div class="caps faint">Also from this ${where}</div><div class="sibs">
        ${sibs.map((x) => html`<button class=${`sib${x.id === s.id ? " on" : ""}`} key=${x.id} onClick=${() => ctx.select({ kind: "suggestion", id: x.id })}>
          <span class=${`kind k-${x.action?.action ?? "note"}`}>${kindOf(x)}</span><span class="ell">${x.title}</span>${isSnoozed(x) ? html`<span class="faint small">snoozed</span>` : null}</button>`)}</div>`}
      <div class="caps faint">History</div>
      <div class="hist"><div>Added by ${s.added_by} · ${when(s.created_at)}</div>
        ${s.handoff && html`<div>Handed off by ${s.handoff.by} · ${when(s.handoff.at)}${s.handoff.model ? ` · ${s.handoff.model}` : ""}${s.handoff.comment ? `: “${short(s.handoff.comment, 80)}”` : ""}</div>`}
        ${s.steps?.pushed_at && html`<div>Pushed to Notion · ${when(s.steps.pushed_at)}</div>`}
        ${s.steps?.processed_at && html`<div>Processed · ${when(s.steps.processed_at)}</div>`}</div>
    </div>`;
}

/** @type {[FeedbackReason, string, string][]} */
const WHY = [
  ["not_for_me", "Not for me", "The email needed nothing from me."],
  ["already_done", "Handled already", "It did need me, but it's done."],
  ["wrong_details", "Wrong details", "Right to ask, but the wrong project, date, task or kind of item."],
  ["automated", "Automated", "Automated or bulk mail."],
];

/**
 * Why an email's dismissed item was wrong (ADR 0034), opened from
 * "Dismissed". It stays until sent or cancelled. A reason teaches the
 * classifier strongly; a plain dismissal only weakly.
 * @param {{ item: InboxItem, onSend: (f: FeedbackRequest) => void, onClose: () => void }} p
 */
export function Reason({ item, onSend, onClose }) {
  const [reason, setReason] = useState(/** @type {FeedbackReason|null} */ (null));
  const [note, setNote] = useState("");
  const src = item.source.kind === "email" ? item.source : null;
  const send = () => reason && onSend({ reason, comment: note.trim() || null });
  return html`<div class="veil">
    <div class="sheetbox reason" role="dialog" aria-label="Why was this wrong?"
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        e.stopPropagation();
        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
          e.preventDefault();
          send();
        }
      }}>
      <div class="hh"><span class="caps faint">Why was this wrong?</span>
        <b class="ell">${item.title || "Untitled"}</b>
        ${src && html`<span class="faint small ell">${[src.from, src.subject].filter(Boolean).join(" · ")}</span>`}</div>
      <div class="seg">${WHY.map(([r, label]) => html`<button key=${r} class=${r === reason ? "on" : ""} aria-pressed=${r === reason} onClick=${() => setReason(r)}>${label}</button>`)}</div>
      <span class="faint small">${reason ? WHY.find(([r]) => r === reason)?.[2] : "Pick what was wrong; the email classifier learns from it."}</span>
      <textarea class="mdedit" rows="3" maxLength="300" placeholder="In your words, e.g. Mara handles these (optional)" value=${note}
        onInput=${(/** @type {any} */ e) => setNote(e.currentTarget.value)}></textarea>
      <div class="actions">
        <span class="hint khint" style="margin:0 auto 0 0">⌘↵ sends</span>
        <button class="btn quiet" onClick=${onClose}>Cancel</button>
        <button class="btn primary" disabled=${!reason} onClick=${send}>Send</button>
      </div>
    </div>
  </div>`;
}
