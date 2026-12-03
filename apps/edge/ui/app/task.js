// @ts-check
// One task: its project and parent task in the crumb, the title, then
// chips for status, priority, size, date and people (only those set; +
// adds the rest), its database's other properties as Details (those set,
// and the mapping's pinned ones always), its
// subtasks (ADR 0022), the tasks it is blocked by and blocking (ADR 0028)
// and its page body (ADR 0017, 0021), read from the hub when the pane
// opens. Each change is its own write with an Undo, shown at once and
// marked until the hub confirms.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { ago, daysFrom, dom, dueLabel, isOpen, MO, mon, PRIORITY, propLabel, shortDate, STATUS } from "./format.js";
import { dueCls } from "./model.js";
import { Editable } from "./calendar.js";
import { normalize } from "./blocks.js";
import { BodyEditor, checklist, Markdown } from "./notes.js";
import { Avatars, chainOf, flagOk, ICON, PendingTag, PMark, PriBars } from "./parts.js";
import { sizeName, StatusIcon } from "./sizes.js";
import { Dependencies, isBlocked } from "./blockers.js";
import { Subtasks } from "./subtasks.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskDetails} TaskDetails
 * @typedef {import("../types/views").TaskBody} TaskBody
 * @typedef {import("../types/views").PropertyInfo} PropertyInfo
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").TaskWarning} TaskWarning
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").MenuReq} MenuReq
 */

/** Property types whose values are people. */
const PEOPLE = ["people", "created_by", "last_edited_by"];

/** @type {Record<TaskWarning, string>} */
export const WTXT = {
  overdue: "overdue",
  no_status: "it has no status",
  blocked: "waiting",
  unblocked: "ready to start: everything it waited for is done",
  idle_in_progress: "in progress but not edited in 14 days",
  idle_priority: "high priority but not edited in 14 days",
  unassigned: "nobody is on it",
  stale: "not edited in 30 days",
};

/** @param {{ task: TaskItem, ctx: Ctx, onClose: () => void }} p */
export function TaskPane({ task: t, ctx, onClose }) {
  const { m } = ctx;
  const [details, setDetails] = useState(/** @type {TaskDetails|null} */ (null));
  // Read again after each confirmed write or sync, which moves updated_at.
  useEffect(() => {
    let live = true;
    api.taskDetails(t.ref).then(
      (d) => live && setDetails(d),
      (e) => live && setDetails({ error: message(e) }),
    );
    return () => {
      live = false;
    };
  }, [t.ref, t.updated_at]);
  // Details added from + while still empty, shown until the pane moves on.
  const [adding, setAdding] = useState(/** @type {string[]} */ ([]));
  useEffect(() => setAdding([]), [t.ref]);
  const ro = !t.writable;
  const P = m.project(t.project);
  const open = isOpen(t.status);
  const narrow = ctx.tier === "narrow";
  const warnings = open && !ctx.relevant.has(t.ref) ? m.flags.get(t.ref) ?? [] : [];
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref });
  const who = t.assignees ?? [];
  const near = t.due ? Math.abs(daysFrom(t.due, m.today)) < 7 : false;
  const db = m.dbOf(t) ?? details?.database;
  const chain = chainOf(m, t);
  const fresh = t.ref.startsWith("new:");
  const { values, rows, note } = propRows(t, details);
  const visible = rows.filter((p) => p.pinned || !blank(values[p.name]) || adding.includes(p.name));
  const addable = ro ? [] : rows.filter((p) => !p.pinned && p.writable && EDITORS.includes(p.type) && blank(values[p.name]) && !adding.includes(p.name));
  /** @param {PropertyInfo} p @returns {(v: unknown) => void} */
  const setter = (p) => (v) => ctx.change(t, { properties: { [p.name]: v } }, `${propLabel(p.name)} changed`);
  /** A detail picked from +: a menu for a choice or a date, a tick, or an empty line to type in. @param {PropertyInfo} p @param {MenuReq["at"]} at */
  const addProp = (p, at) => {
    if (MENUS.includes(p.type)) ctx.menu({ kind: "t-prop", at, ref: t.ref, prop: p, value: null, chosen: [], set: setter(p) });
    else if (p.type === "checkbox") setter(p)(true);
    else setAdding([...adding, p.name]);
  };
  const canMove = !ro && !fresh;
  const canParent = !ro && !fresh && !!db?.subtask_field;
  const blocked = isBlocked(t);
  const prev = ctx.trail.length ? ctx.trail[ctx.trail.length - 1] : null;
  const backTitle = prev ? m.task(prev)?.title || "Back" : "";
  return html`
    <div class="dbar">
      ${narrow && html`<button class="ib" onClick=${onClose} aria-label="Back">${ICON.back}</button>`}
      ${!narrow && ctx.back && html`<button class="pback" onClick=${ctx.back} title="Back to the task you came from (⌘[)">${ICON.left}<span>${backTitle}</span></button>`}
      <span class="pcrumb">
        <${PMark} m=${m} id=${t.project} />
        ${t.project ? html`<button class="lnk ell" title=${P.alias ? `${P.full} in Notion` : P.name} onClick=${() => t.project && ctx.openProject(t.project)}>${P.name}</button>` : html`<span>No project</span>`}
        ${canMove && html`<button class="cdn" id="task-project" onClick=${menu("t-move")} title="Move to another project (M)" aria-label="Move to another project">${ICON.down}</button>`}
        ${chain.map((a, i) => html`<span class="sep" key=${`s${a.ref}`}>›</span><button key=${a.ref} class="lnk ell" title=${a.title} onClick=${() => ctx.follow(a.ref)}>${a.title || "Untitled"}</button>
          ${i === chain.length - 1 && canParent && html`<button class="cdn" id="task-parent" key="cdn" onClick=${menu("t-parent")} title="Make it a subtask of another task" aria-label="Change its parent task">${ICON.down}</button>`}`)}
      </span>
      <span class="grow"></span>
      <${PendingTag} mark=${ctx.mark(t.ref)} />
      ${t.thread && html`<button class="mini" title=${`The thread this task was handed off to${t.thread.model ? `, with ${t.thread.model}` : ""}${t.thread.machine ? `, on ${t.thread.machine}` : ""}, started ${ago(t.thread.started_at)}`}
        onClick=${() => t.thread && ctx.open(t.thread.link)}>Open in T3</button>`}
      ${ctx.handoff && !ro && !fresh && html`<button class="ib" id="task-handoff" title="Hand off: give the task to an agent in T3 (H)" aria-label="Hand off" onClick=${() => ctx.handoff?.(t)}>${ICON.agent}</button>`}
      ${!ro && html`<button class="dbtn" id="task-done" onClick=${() => ctx.finish(t)} title=${open ? "Mark done (X)" : "Reopen (X)"}>${open ? html`${ICON.check}Done` : "Reopen"}</button>`}
      <button class="ib" onClick=${menu("ctx")} title="More" aria-label="More">${ICON.dots}</button>
      ${!narrow && html`<button class="ib" onClick=${onClose} title="Close (Esc)" aria-label="Close">${ICON.x}</button>`}
    </div>
    <div class="dscroll" data-sc=${`pane:${t.ref}`}>
      ${warnings.length > 0 &&
      html`<div class="callout">${ICON.warn}<span>Flagged in Review: ${warnings.map((w) => WTXT[w] ?? w).join("; ")}.</span>
        <button class="mini" onClick=${() => ctx.act(`Still relevant: ${t.title.slice(0, 30)}`, flagOk(ctx, t.ref))}>Still relevant</button></div>`}
      ${ro && html`<div class="callout ro">${ICON.lock}<span>This task's account is read-only in Atrium. Change it in Notion.</span></div>`}
      <div class="dhead">
        <${Editable} value=${t.title || "Untitled"} ro=${ro} id="task-title" onSave=${(/** @type {string} */ v) => ctx.change(t, { title: v }, "Task renamed")} />
        <div class="chips">
          <button class=${`chip${blocked ? " bad" : ""}`} id="task-status" disabled=${ro} onClick=${menu("t-status")} title="Status">
            <${StatusIcon} t=${t} sm />${t.status_option ?? STATUS[t.status ?? "todo"]}</button>
          ${t.priority && html`<button class=${`chip${t.priority === "urgent" ? " bad" : ""}`} id="task-priority" disabled=${ro} onClick=${menu("t-pri")} title="Priority (P)"><${PriBars} p=${t.priority} />${PRIORITY[t.priority]}</button>`}
          ${t.size && html`<button class="chip" id="task-size" disabled=${ro || !db?.size_field} onClick=${menu("t-status")} title="Size: the task's own effort"><${StatusIcon} t=${{ size: t.size }} sm plain />${sizeName(t.size)}</button>`}
          ${t.due && html`<button class="chip" id="task-due" disabled=${ro} onClick=${menu("t-due")} title="Due date (D)">${ICON.calendar}
            <span class=${`due ${dueCls(t, m.today)}`}>${dueLabel(t.due, m.today)}</span>${near && html`<span class="sub">${dom(t.due)} ${MO[mon(t.due)]}</span>`}</button>`}
          ${who.length > 0 && html`<button class="chip" id="task-people" disabled=${ro || !P.people.length} onClick=${menu("t-who")} title="People (A)">
            <${Avatars} ids=${who} m=${m} /><span class="ell">${who.map((a) => (a === m.me ? `${m.first(a)} (me)` : m.first(a))).join(", ")}</span></button>`}
          ${!ro && html`<button class="chip add" id="task-add" title="Add a property" aria-label="Add a property"
            onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "t-add", at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref, props: addable, add: addProp })}>${ICON.plus}</button>`}
        </div>
      </div>
      ${visible.length > 0 &&
      html`<section class="details">
        <h4 class="caps">Details</h4>
        <dl class="kv">
          ${visible.map((p) => html`<dt key=${`dt-${p.name}`} title=${p.name}>${propLabel(p.name)}</dt>
            <dd key=${`dd-${p.name}`}><${PropField} info=${p} value=${values[p.name]} ro=${ro || !p.writable} ctx=${ctx} task=${t}
              fresh=${adding.includes(p.name) && blank(values[p.name])} set=${setter(p)} /></dd>`)}
        </dl>
      </section>`}
      <div class="links">
        <${Subtasks} key=${`subs:${t.ref}`} t=${t} ctx=${ctx} body=${details?.body} ro=${ro || fresh} canLink=${!!db?.subtask_field} />
        <${Dependencies} key=${`deps:${t.ref}`} t=${t} ctx=${ctx} ro=${ro || fresh} can=${!!db?.dependency_field} note=${note} />
      </div>
      <${Notes} key=${t.ref} task=${t} details=${details} ro=${ro} ctx=${ctx} />
    </div>
    <div class="dfoot"><span class="grow">Edited ${ago(t.updated_at)}</span>
      ${!ro && !fresh && html`<button class="mini danger" onClick=${() => ctx.remove(t)} title="Delete the task: it goes to Notion's trash (⌘⌫)">Delete</button>`}</div>`;
}

/** Property types the pane can write: chosen from a menu, or typed. */
const MENUS = ["select", "status", "multi_select", "date"];
const EDITORS = [...MENUS, "checkbox", "number", "rich_text", "url", "email", "phone_number"];

/** Nothing set: no value, an empty list or text, or an unticked box. @param {unknown} v */
const blank = (v) => v === null || v === undefined || v === "" || v === false || (Array.isArray(v) && v.length === 0);

/**
 * The database's other properties and their values: the read, with the
 * pending and confirmed writes on the cached task winning over it.
 * @param {TaskItem} t @param {TaskDetails|null} details
 */
function propRows(t, details) {
  /** @type {Record<string, unknown>} */
  const values = { ...(details?.task?.properties ?? {}), ...(t.properties ?? {}) };
  const all = details?.database?.properties ?? [];
  /** @type {PropertyInfo[]} */
  // Pinned ones show on every task, even one that has no value for them yet.
  const rows = all.filter((p) => !p.field && (p.pinned || p.name in values));
  for (const name of Object.keys(values)) {
    if (!all.some((p) => p.name === name)) rows.push({ name, type: "", writable: false });
  }
  // What it waits for that is not a task shows with the tasks it waits for.
  const w = all.find((p) => p.field === "waiting_on");
  const note = w ? { name: w.name, value: typeof values[w.name] === "string" ? /** @type {string} */ (values[w.name]) : "", writable: w.writable } : null;
  return { values, rows, note };
}

/** @param {unknown} v @param {string} type @param {Ctx} ctx @returns {string} */
function shown(v, type, ctx) {
  if (v === null || v === undefined || v === "") return "—";
  if (Array.isArray(v)) return v.length ? v.map((x) => shown(x, type, ctx)).join(", ") : "—";
  if (typeof v === "boolean") return v ? "Yes" : "No";
  if (typeof v === "object") {
    const d = /** @type {{ start?: string, end?: string }} */ (v);
    return d.start ? `${day(d.start)}${d.end ? ` → ${day(d.end)}` : ""}` : JSON.stringify(v);
  }
  if (PEOPLE.includes(type)) return ctx.m.person(String(v));
  if (typeof v === "string" && /^\d{4}-\d{2}-\d{2}$/.test(v)) return shortDate(v);
  return String(v);
}

/** A date, or a date and time, as the pane writes it. @param {string} s */
const day = (s) => (s.length === 10 ? shortDate(s) : `${shortDate(s.slice(0, 10))} ${s.slice(11, 16)}`);

/**
 * One of the database's other properties, edited in place: a choice or a
 * date opens a menu, text is typed into the line itself.
 * @param {{ info: PropertyInfo, value: unknown, ro: boolean, ctx: Ctx, task: TaskItem, fresh: boolean, set: (v: unknown) => void }} p
 */
function PropField({ info, value, ro, ctx, task, fresh, set }) {
  const type = info.type;
  const chosen = Array.isArray(value) ? value.map(String) : [];
  const tags = chosen.map((c) => html`<span class="tag" key=${c}>${c}</span>`);
  if (ro) {
    if (type === "url" && typeof value === "string" && value) return html`<button class="lnk ell" onClick=${() => ctx.open(value)}>${value}</button>`;
    if (type === "multi_select") return html`<span class="pv">${tags}</span>`;
    return html`<span class="pv pval">${shown(value, type, ctx)}</span>`;
  }
  /** @param {Event} e */
  const pick = (e) => ctx.menu({ kind: "t-prop", at: /** @type {HTMLElement} */ (e.currentTarget), ref: task.ref, prop: info, value: value ?? null, chosen: [...chosen], set });
  const none = (/** @type {string} */ s) => html`<span class="faint">${s}</span>`;
  switch (type) {
    case "checkbox":
      return html`<label class="pv pchk"><input type="checkbox" checked=${value === true} onChange=${(/** @type {any} */ e) => set(e.currentTarget.checked)} />${value === true ? "Yes" : "No"}</label>`;
    case "select":
    case "status":
      return html`<button class="pv" onClick=${pick}>${value ? String(value) : none("Choose…")}</button>`;
    case "multi_select":
      return html`<button class="pv" onClick=${pick}>${tags.length ? tags : none("Choose…")}</button>`;
    case "date":
      if (value === null || value === undefined || (typeof value === "string" && value.length === 10)) {
        return html`<button class="pv" onClick=${pick}>${value ? shortDate(String(value)) : none("Pick a date…")}</button>`;
      }
      return html`<span class="pv pval">${shown(value, type, ctx)}</span>`;
    case "number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="number" focus=${fresh} save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : Number(v))} />`;
    case "url":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="text" focus=${fresh} save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : v)} />
        ${typeof value === "string" && value && html`<button class="ib" title="Open the link" aria-label="Open the link" onClick=${() => ctx.open(value)}>${ICON.ext}</button>`}`;
    case "rich_text":
    case "email":
    case "phone_number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="text" focus=${fresh} save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : v)} />`;
    default:
      return html`<span class="pv pval">${shown(value, type, ctx)}</span>`;
  }
}

/**
 * Text typed into the line itself: saved on blur or Enter, Esc puts it back.
 * @param {{ value: string, kind: string, focus?: boolean, save: (v: string) => void }} p
 */
function TextField({ value, kind, focus, save }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  return html`<input type=${kind === "number" ? "number" : "text"} class="pv inl" value=${v} placeholder="Empty"
    ref=${(/** @type {HTMLInputElement|null} */ el) => focus && el && !el.dataset.f && ((el.dataset.f = "1"), el.focus())}
    onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)}
    onBlur=${() => v !== value && save(v)}
    onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
      if (e.key === "Enter") /** @type {HTMLElement} */ (e.currentTarget).blur();
      else if (e.key === "Escape" && v !== value) {
        e.stopPropagation();
        setV(value);
      }
    }} />`;
}

/** The page body: rendered, with Edit for Markdown the hub can replace, or
 * read-only with a box to add to its end.
 * @param {{ task: TaskItem, details: TaskDetails|null, ro: boolean, ctx: Ctx }} p */
function Notes({ task: t, details, ro, ctx }) {
  const body = details?.body;
  const [draft, setDraft] = useState(/** @type {string|null} */ (null));
  // What was saved, shown until the body is read again.
  const [saved, setSaved] = useState(/** @type {string|null} */ (null));
  const [append, setAppend] = useState("");
  // Editing the Markdown itself instead of blocks.
  const [raw, setRaw] = useState(false);
  useEffect(() => setSaved(null), [body?.version]);
  const text = saved ?? body?.markdown ?? "";
  const cl = body ? checklist(text) : null;
  /** @param {string} next @param {string} msg */
  const save = (next, msg) => {
    if (!body || normalize(next) === normalize(text)) return;
    // The Undo writes the text back as it was.
    ctx.change(t, { body: next, body_version: body.version }, msg, { body: text });
    setSaved(next);
  };
  /** @param {number} line */
  const check = (line) => {
    const ls = text.split("\n");
    ls[line] = ls[line].replace(/\[( |x|X)\]/, (x) => (x === "[ ]" ? "[x]" : "[ ]"));
    save(ls.join("\n"), "Checklist changed");
  };
  const editable = !!body?.editable && !ro;
  const head = html`<h4 class="caps">Notes
    ${cl && html`<span class="prog"><i style=${`width:${(cl.done / cl.total) * 100}%`}></i></span><span class="pc">${cl.done} of ${cl.total}</span>`}
    <span class="grow"></span>
    ${editable && draft === null && text && html`<button class="mini" onClick=${() => setDraft(text)}>Edit</button>`}
  </h4>`;
  if (!body) {
    return html`<section class="notes">${head}
      <p class="none">${details ? `The page body could not be read${ctx.offline ? " while the hub is unreachable" : ""}: ${details.error ?? "unknown error"}` : "Reading the page…"}</p></section>`;
  }
  if (draft !== null) {
    const done = () => {
      save(draft, "Notes saved");
      setDraft(null);
    };
    return html`<section class="notes"
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            done();
          } else if (e.key === "Escape") {
            e.stopPropagation();
            setDraft(null);
          }
        }}>${head}
      ${raw
        ? html`<textarea class="mdedit" id="task-body" value=${draft} placeholder="Notes, a checklist (- [ ] …), links…" ref=${(/** @type {HTMLTextAreaElement|null} */ el) => el && !el.dataset.f && ((el.dataset.f = "1"), el.focus())}
            onInput=${(/** @type {any} */ e) => setDraft(e.currentTarget.value)}></textarea>`
        : html`<${BodyEditor} id="task-body" value=${draft} onChange=${setDraft} ctx=${ctx} autoFocus placeholder="Notes, a checklist, links… Type / for blocks" />`}
      <div class="actions" style="margin-top:8px">
        <button class="btn primary" onClick=${done}>Save</button>
        <button class="btn quiet" onClick=${() => setDraft(null)}>Cancel</button>
        <span class="hint">${raw ? "Markdown" : html`<kbd>/</kbd> for blocks`} · ⌘↵ saves to the Notion page</span>
        <span class="grow"></span>
        <button class="mini" onClick=${() => setRaw(!raw)}>${raw ? "Edit as blocks" : "Edit as Markdown"}</button>
      </div></section>`;
  }
  return html`<section class="notes">${head}
    ${!body.editable && html`<div class="callout ro" style="margin-bottom:12px">${ICON.lock}<span>Read-only here: ${body.reason ?? "the page has blocks Markdown cannot hold"}.${body.truncated ? " Shown in part." : ""} Open it in Notion to edit${ro ? "" : ", or add to the end"}.</span></div>`}
    ${text.trim()
      ? html`<${Markdown} md=${text} ctx=${ctx} onCheck=${editable ? check : undefined} />`
      : editable
        ? html`<button class="mdempty" onClick=${() => setDraft("")}>Add notes, a checklist, links…</button>`
        : html`<p class="none">No notes.</p>`}
    ${!body.editable && !ro &&
    html`<div class="append"><input value=${append} placeholder="Add to the end…" onInput=${(/** @type {any} */ e) => setAppend(e.currentTarget.value)}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && append.trim() && (ctx.change(t, { append_body: append }, "Added to the notes", null), setAppend(""))} />
      <button class="btn" disabled=${!append.trim()} onClick=${() => { ctx.change(t, { append_body: append }, "Added to the notes", null); setAppend(""); }}>Add</button></div>`}
  </section>`;
}
