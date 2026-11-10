// @ts-check
// One task: title, status, priority, date, people and project, then its
// database's other properties and its page body (ADR 0017), read from the
// hub when the pane opens. Each change is its own write with an Undo,
// shown at once and marked until the hub confirms.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { ago, daysFrom, dom, dueLabel, isOpen, MO, mon, PRIORITY, STATUS } from "./format.js";
import { dueCls } from "./model.js";
import { Editable } from "./calendar.js";
import { Avatars, flagOk, ICON, PendingTag, PMark, PriBars, StatusBox } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskDetails} TaskDetails
 * @typedef {import("../types/views").TaskBody} TaskBody
 * @typedef {import("../types/views").PropertyInfo} PropertyInfo
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").TaskWarning} TaskWarning
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** Property types whose values are people. */
const PEOPLE = ["people", "created_by", "last_edited_by"];

/** @type {Record<TaskWarning, string>} */
export const WTXT = {
  overdue: "overdue",
  blocked: "blocked",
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
  const ro = !t.writable;
  const P = m.project(t.project);
  const open = isOpen(t.status);
  const narrow = ctx.tier === "narrow";
  const warnings = open && !ctx.relevant.has(t.ref) ? m.flags.get(t.ref) ?? [] : [];
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref });
  const statuses = details?.database?.statuses ?? P.statuses;
  const who = t.assignees ?? [];
  const near = t.due ? Math.abs(daysFrom(t.due, m.today)) < 7 : false;
  return html`
    <div class="dbar">
      ${narrow && html`<button class="ib" onClick=${onClose} aria-label="Back">${ICON.back}</button>`}
      <${PMark} m=${m} id=${t.project} />
      ${t.project ? html`<button class="lnk ell" onClick=${() => t.project && ctx.openProject(t.project)}>${P.name}</button>` : html`<span>No project</span>`}
      <span class="grow"></span>
      <${PendingTag} mark=${ctx.mark(t.ref)} />
      ${t.url && html`<button class="ib" title="Open in Notion" aria-label="Open in Notion" onClick=${() => t.url && ctx.open(t.url)}>${ICON.ext}</button>`}
      ${!narrow && html`<button class="ib" onClick=${onClose} title="Close (Esc)" aria-label="Close">${ICON.x}</button>`}
    </div>
    <div class="dscroll" data-sc=${`pane:${t.ref}`}>
      ${warnings.length > 0 &&
      html`<div class="callout">${ICON.warn}<span>Flagged in Review: ${warnings.map((w) => WTXT[w] ?? w).join("; ")}.</span>
        <button class="mini" onClick=${() => ctx.act(`Still relevant: ${t.title.slice(0, 30)}`, flagOk(ctx, t.ref))}>Still relevant</button></div>`}
      ${ro && html`<div class="callout ro">${ICON.lock}<span>This task's account is read-only in Atrium. Change it in Notion.</span></div>`}
      <${Editable} value=${t.title || "Untitled"} ro=${ro} id="task-title" onSave=${(/** @type {string} */ v) => ctx.change(t, { title: v }, "Task renamed")} />
      <dl class="props">
        <dt class="caps">Status</dt>
        <dd>
          <button class="pill" id="task-status" disabled=${ro} onClick=${menu("t-status")}><${StatusBox} s=${t.status ?? "todo"} sm />${t.status_option ?? STATUS[t.status ?? "todo"]}${!ro && ICON.down}</button>
          ${open && !ro && html`<button class="mini" onClick=${() => ctx.finish(t)}>Mark done</button>`}
          ${!open && !ro && html`<button class="mini" onClick=${() => ctx.finish(t)}>Reopen</button>`}
          ${statuses.length > 0 && !ro && html`<span class="faint small">${statuses.length} statuses in this database</span>`}
        </dd>
        <dt class="caps">Priority</dt>
        <dd><button class=${`pill${t.priority ? "" : " ghost"}`} id="task-priority" disabled=${ro} onClick=${menu("t-pri")}><${PriBars} p=${t.priority} />${PRIORITY[t.priority ?? "none"]}${!ro && ICON.down}</button></dd>
        <dt class="caps">Due</dt>
        <dd><button class=${`pill${t.due ? "" : " ghost"}`} id="task-due" disabled=${ro} onClick=${menu("t-due")}>
          ${t.due ? html`<span class=${`due ${dueCls(t, m.today)}`}>${dueLabel(t.due, m.today)}</span>${near && html`<span class="faint">${dom(t.due)} ${MO[mon(t.due)]}</span>`}` : "No date"}${!ro && ICON.down}</button></dd>
        <dt class="caps">People</dt>
        <dd>
          ${who.map((a) => html`<span class="person" key=${a}><${Avatars} ids=${[a]} m=${m} />${m.first(a)}${a === m.me ? " (me)" : ""}</span>`)}
          ${P.people.length > 0 && !ro
            ? html`<button class="pill ghost" id="task-people" onClick=${menu("t-who")}>${who.length ? "Change" : "Assign"}${ICON.down}</button>`
            : !who.length && html`<span class="faint">${P.people.length || ro ? "Nobody" : "Yours: this database has no people field"}</span>`}
        </dd>
        <dt class="caps">Project</dt>
        <dd>${ro
          ? html`<${PMark} m=${m} id=${t.project} /> ${P.name}`
          : html`<button class="pill" id="task-project" onClick=${menu("t-move")} title="Move to another project (M)"><${PMark} m=${m} id=${t.project} />${P.name}${ICON.down}</button>`}
          ${P.alias && html`<span class="faint">· ${P.full} in Notion</span>`}<span class="faint">· ${t.account}</span></dd>
        <${Properties} task=${t} details=${details} ro=${ro} ctx=${ctx} />
      </dl>
      <${Notes} key=${t.ref} task=${t} details=${details} ro=${ro} ctx=${ctx} />
    </div>
    <div class="dfoot"><span>Edited ${ago(t.updated_at)}</span><span class="grow">Notion · ${t.account}</span>
      ${!ro && !t.ref.startsWith("new:") && html`<button class="mini danger" onClick=${() => ctx.remove(t)} title="Delete the task: it goes to Notion's trash (⌘⌫)">Delete</button>`}</div>`;
}

/** @param {unknown} v @param {string} type @param {Ctx} ctx @returns {string} */
function shown(v, type, ctx) {
  if (v === null || v === undefined || v === "") return "—";
  if (Array.isArray(v)) return v.length ? v.map((x) => shown(x, type, ctx)).join(", ") : "—";
  if (typeof v === "boolean") return v ? "Yes" : "No";
  if (typeof v === "object") {
    const d = /** @type {{ start?: string, end?: string }} */ (v);
    return d.start ? `${d.start}${d.end ? ` → ${d.end}` : ""}` : JSON.stringify(v);
  }
  if (PEOPLE.includes(type)) return ctx.m.person(String(v));
  return String(v);
}

/** The database's other properties, editable where the hub can write them.
 * @param {{ task: TaskItem, details: TaskDetails|null, ro: boolean, ctx: Ctx }} p */
function Properties({ task: t, details, ro, ctx }) {
  // The pending and confirmed writes on the cached task win over the read.
  /** @type {Record<string, unknown>} */
  const values = { ...(details?.task?.properties ?? {}), ...(t.properties ?? {}) };
  const info = (details?.database?.properties ?? []).filter((p) => !p.field);
  /** @type {PropertyInfo[]} */
  const rows = info.filter((p) => p.name in values);
  for (const name of Object.keys(values)) {
    if (!rows.some((p) => p.name === name) && !info.some((p) => p.name === name)) rows.push({ name, type: "", writable: false });
  }
  return rows.map(
    (p) => html`<dt key=${`dt-${p.name}`} class="caps" title=${p.name}>${p.name}</dt>
      <dd key=${`dd-${p.name}`}><${PropField} info=${p} value=${values[p.name]} ro=${ro || !p.writable} ctx=${ctx}
        set=${(/** @type {unknown} */ v) => ctx.change(t, { properties: { [p.name]: v } }, `${p.name} changed`)} /></dd>`,
  );
}

/** @param {{ info: PropertyInfo, value: unknown, ro: boolean, ctx: Ctx, set: (v: unknown) => void }} p */
function PropField({ info, value, ro, ctx, set }) {
  const type = info.type;
  const options = info.options ?? [];
  if (ro) {
    if (type === "url" && typeof value === "string" && value) return html`<button class="lnk" onClick=${() => ctx.open(value)}>${value}</button>`;
    return html`<span class="pval">${shown(value, type, ctx)}</span>`;
  }
  switch (type) {
    case "checkbox":
      return html`<input type="checkbox" checked=${value === true} onChange=${(/** @type {any} */ e) => set(e.currentTarget.checked)} />`;
    case "select":
    case "status":
      return html`<select class="field" onChange=${(/** @type {any} */ e) => set(e.currentTarget.value || null)}>
        ${(type === "select" || !value) && html`<option value="" selected=${!value}>None</option>`}
        ${options.map((o) => html`<option value=${o.name} selected=${o.name === value}>${o.name}</option>`)}
      </select>`;
    case "multi_select": {
      const chosen = Array.isArray(value) ? value.map(String) : [];
      const rest = options.filter((o) => !chosen.includes(o.name));
      return html`${chosen.map(
        (c) => html`<span class="person" key=${c}>${c}<button class="x" aria-label=${`Remove ${c}`} onClick=${() => set(chosen.filter((x) => x !== c))}>×</button></span>`,
      )}
      ${rest.length > 0 &&
      html`<select class="field" value="" onChange=${(/** @type {any} */ e) => e.currentTarget.value && set([...chosen, e.currentTarget.value])}>
        <option value="">Add…</option>
        ${rest.map((o) => html`<option value=${o.name}>${o.name}</option>`)}
      </select>`}`;
    }
    case "date":
      if (value === null || value === undefined || (typeof value === "string" && value.length === 10)) {
        return html`<input type="date" class="field" value=${value ?? ""} onChange=${(/** @type {any} */ e) => set(e.currentTarget.value || null)} />
          ${value && html`<button class="mini" onClick=${() => set(null)}>Clear</button>`}`;
      }
      return html`<span class="pval">${shown(value, type, ctx)}</span>`;
    case "number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="number" save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : Number(v))} />`;
    case "rich_text":
    case "url":
    case "email":
    case "phone_number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="text" save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : v)} />`;
    default:
      return html`<span class="pval">${shown(value, type, ctx)}</span>`;
  }
}

/** A text input that saves on blur or Enter. @param {{ value: string, kind: string, save: (v: string) => void }} p */
function TextField({ value, kind, save }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  return html`<input type=${kind === "number" ? "number" : "text"} class="field" value=${v}
    onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)}
    onBlur=${() => v !== value && save(v)}
    onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && /** @type {HTMLElement} */ (e.currentTarget).blur()} />`;
}

/** Checklist items in a Markdown body. @param {string} md */
export function checklist(md) {
  const total = (md.match(/^\s*[-*] \[[ xX]\]/gm) ?? []).length;
  const done = (md.match(/^\s*[-*] \[[xX]\]/gm) ?? []).length;
  return total ? { total, done } : null;
}

/** Inline Markdown: bold, italic, strikethrough, code and links. @param {string} s @param {Ctx} ctx @returns {unknown[]} */
function inline(s, ctx) {
  /** @type {unknown[]} */
  const out = [];
  const re = /(\*\*([^*]+)\*\*)|(~~([^~]+)~~)|(`([^`]+)`)|(\[([^\]]+)\]\(([^)\s]+)\))|(\*([^*]+)\*)/g;
  let at = 0;
  for (let m = re.exec(s); m; m = re.exec(s)) {
    if (m.index > at) out.push(s.slice(at, m.index));
    if (m[2]) out.push(html`<b>${m[2]}</b>`);
    else if (m[4]) out.push(html`<s>${m[4]}</s>`);
    else if (m[6]) out.push(html`<code>${m[6]}</code>`);
    else if (m[8]) {
      const url = m[9];
      out.push(/^https:/.test(url) ? html`<a href="#" onClick=${(/** @type {Event} */ e) => { e.preventDefault(); ctx.open(url); }} title=${url}>${m[8]}</a>` : m[8]);
    } else if (m[11]) out.push(html`<i>${m[11]}</i>`);
    at = m.index + m[0].length;
  }
  if (at < s.length) out.push(s.slice(at));
  return out;
}

/**
 * The page body as Markdown, rendered: headings, lists, to-dos (tick them
 * when the body is editable), quotes, code and paragraphs.
 * @param {{ md: string, ctx: Ctx, onCheck?: (line: number) => void }} p
 */
export function Markdown({ md, ctx, onCheck }) {
  /** @type {unknown[]} */
  const out = [];
  /** @type {string[]} */
  let para = [];
  const flush = () => {
    if (para.length) out.push(html`<p key=${out.length}>${inline(para.join(" "), ctx)}</p>`);
    para = [];
  };
  const lines = md.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const ln = lines[i];
    let m;
    if (ln.startsWith("```")) {
      flush();
      const code = [];
      for (i++; i < lines.length && !lines[i].startsWith("```"); i++) code.push(lines[i]);
      out.push(html`<pre key=${out.length}><code>${code.join("\n")}</code></pre>`);
    } else if ((m = ln.match(/^(#{1,4})\s+(.*)/))) {
      flush();
      out.push(html`<div key=${out.length} class=${`mh l${m[1].length}`}>${inline(m[2], ctx)}</div>`);
    } else if ((m = ln.match(/^(\s*)[-*]\s+\[( |x|X)\]\s+(.*)/))) {
      flush();
      const on = m[2] !== " ";
      const line = i;
      out.push(html`<div key=${out.length} class=${`li${on ? " on" : ""}`} style=${`margin-left:${m[1].length * 9}px`}>
        <${StatusBox} s=${on ? "done" : "todo"} sm onClick=${onCheck ? () => onCheck(line) : undefined} disabled=${!onCheck} label=${on ? "Untick" : "Tick"} />
        <span>${inline(m[3], ctx)}</span></div>`);
    } else if ((m = ln.match(/^(\s*)(?:[-*]|(\d+)\.)\s+(.*)/))) {
      flush();
      out.push(html`<div key=${out.length} class="li" style=${`margin-left:${m[1].length * 9}px`}><i>${m[2] ? `${m[2]}.` : "•"}</i><span>${inline(m[3], ctx)}</span></div>`);
    } else if ((m = ln.match(/^>\s?(.*)/))) {
      flush();
      out.push(html`<div key=${out.length} class="quote">${inline(m[1], ctx)}</div>`);
    } else if (/^\s*(---|\*\*\*)\s*$/.test(ln)) {
      flush();
      out.push(html`<hr key=${out.length} />`);
    } else if (!ln.trim()) flush();
    else para.push(ln.trim());
  }
  flush();
  return html`<div class="md">${out}</div>`;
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
  useEffect(() => setSaved(null), [body?.version]);
  const text = saved ?? body?.markdown ?? "";
  const cl = body ? checklist(text) : null;
  /** @param {string} next @param {string} msg */
  const save = (next, msg) => {
    if (!body || next === text) return;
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
    return html`<section class="notes">${head}
      <textarea class="mdedit" id="task-body" value=${draft} placeholder="Notes, a checklist (- [ ] …), links…" ref=${(/** @type {HTMLTextAreaElement|null} */ el) => el && !el.dataset.f && ((el.dataset.f = "1"), el.focus())}
        onInput=${(/** @type {any} */ e) => setDraft(e.currentTarget.value)}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            save(draft, "Notes saved");
            setDraft(null);
          } else if (e.key === "Escape") {
            e.stopPropagation();
            setDraft(null);
          }
        }}></textarea>
      <div class="actions" style="margin-top:8px">
        <button class="btn primary" onClick=${() => { save(draft, "Notes saved"); setDraft(null); }}>Save</button>
        <button class="btn quiet" onClick=${() => setDraft(null)}>Cancel</button>
        <span class="hint">Markdown · saved to the Notion page</span>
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
