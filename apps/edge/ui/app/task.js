// @ts-check
// One task, editable: title, status, due date, priority and people, then
// its page body and its database's other properties, which are read from
// the hub when the pane opens. Each change is its own write, shown at once
// and marked until the hub confirms.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { addDays, ago, PRIORITY, STATUS } from "./format.js";
import { Dot, ICON, PendingTag } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {import("../types/views").Priority} Priority
 * @typedef {import("../types/views").TaskDetails} TaskDetails
 * @typedef {import("../types/views").TaskBody} TaskBody
 * @typedef {import("../types/views").StatusOption} StatusOption
 * @typedef {import("../types/views").PropertyInfo} PropertyInfo
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @type {TaskStatus[]} */
const STATUSES = ["todo", "in_progress", "blocked", "done"];

/** Property types whose values are people. */
const PEOPLE = ["people", "created_by", "last_edited_by"];

/** @param {{ task: TaskItem, ctx: Ctx, onOpen: (url: string) => void }} p */
export function TaskPane({ task: t, ctx, onOpen }) {
  const [title, setTitle] = useState(t.title);
  useEffect(() => setTitle(t.title), [t.ref, t.title]);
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
  const project = ctx.project(t.project);
  const assignees = t.assignees ?? [];
  const candidates = ctx.peopleOf(t.project).filter((p) => !assignees.includes(p));
  /** @param {UpdateTaskRequest} change */
  const update = (change) => ctx.update(t, change);
  const saveTitle = () => {
    const v = title.trim();
    if (v && v !== t.title) update({ title: v });
    else setTitle(t.title);
  };
  const statuses = details?.database?.statuses ?? [];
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
        <dd>${statuses.length
          ? html`<${StatusSelect} task=${t} statuses=${statuses} ro=${ro} update=${update} />`
          : html`<div class="statusseg" role="group" aria-label="Status">
              ${STATUSES.map(
                (s) => html`<button key=${s} aria-pressed=${(t.status ?? "todo") === s} disabled=${ro}
                  onClick=${() => (t.status ?? "todo") !== s && update({ status: s })}>${STATUS[s]}</button>`,
              )}
            </div>`}
        </dd>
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
        <${Properties} task=${t} details=${details} ro=${ro} ctx=${ctx} update=${update} onOpen=${onOpen} />
      </dl>
      <div><${PendingTag} mark=${ctx.mark(t.ref)} /></div>
      <${Body} details=${details} ro=${ro} update=${update} />
    </div>
    <div class="dfoot"><span>Edited ${ago(t.updated_at)}</span><code title="The task's ref">${t.ref}</code></div>`;
}

/** The database's own status options, grouped as Notion groups them.
 * @param {{ task: TaskItem, statuses: StatusOption[], ro: boolean, update: (c: UpdateTaskRequest) => void }} p */
function StatusSelect({ task: t, statuses, ro, update }) {
  /** @type {[string, StatusOption[]][]} */
  const groups = [];
  for (const s of statuses) {
    const g = s.group ?? "";
    const last = groups[groups.length - 1];
    if (last && last[0] === g) last[1].push(s);
    else groups.push([g, [s]]);
  }
  /** @param {StatusOption} s */
  const option = (s) => html`<option key=${s.name} value=${s.name} selected=${s.name === t.status_option}>${s.name}</option>`;
  return html`<select id="task-status" disabled=${ro}
    onChange=${(/** @type {any} */ e) => e.currentTarget.value && update({ status_option: e.currentTarget.value })}>
    ${!t.status_option && html`<option value="" selected>${t.status ? STATUS[t.status] : "None"}</option>`}
    ${groups.map(([g, opts]) => (g ? html`<optgroup label=${g}>${opts.map(option)}</optgroup>` : opts.map(option)))}
  </select>`;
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
  if (PEOPLE.includes(type)) return ctx.person(String(v));
  return String(v);
}

/** The database's other properties, editable where the hub can write them.
 * @param {{ task: TaskItem, details: TaskDetails|null, ro: boolean, ctx: Ctx,
 *   update: (c: UpdateTaskRequest) => void, onOpen: (url: string) => void }} p */
function Properties({ task: t, details, ro, ctx, update, onOpen }) {
  // The pending and confirmed writes on the cached task win over the read.
  /** @type {Record<string, unknown>} */
  const values = { ...(details?.task?.properties ?? {}), ...(t.properties ?? {}) };
  const info = (details?.database?.properties ?? []).filter((p) => !p.field);
  /** @type {PropertyInfo[]} */
  const rows = info.filter((p) => p.name in values);
  for (const name of Object.keys(values)) {
    if (!rows.some((p) => p.name === name) && !info.some((p) => p.name === name)) {
      rows.push({ name, type: "", writable: false });
    }
  }
  return rows.map(
    (p) => html`<dt key=${`dt-${p.name}`} title=${p.name}>${p.name}</dt>
      <dd key=${`dd-${p.name}`}><${PropField} info=${p} value=${values[p.name]} ro=${ro || !p.writable} ctx=${ctx}
        onOpen=${onOpen} set=${(/** @type {unknown} */ v) => update({ properties: { [p.name]: v } })} /></dd>`,
  );
}

/** @param {{ info: PropertyInfo, value: unknown, ro: boolean, ctx: Ctx, onOpen: (url: string) => void, set: (v: unknown) => void }} p */
function PropField({ info, value, ro, ctx, onOpen, set }) {
  const type = info.type;
  const options = info.options ?? [];
  if (ro) {
    if (type === "url" && typeof value === "string" && value) {
      return html`<button class="link" onClick=${() => onOpen(value)}>${value}</button>`;
    }
    return html`<span class="pval">${shown(value, type, ctx)}</span>`;
  }
  switch (type) {
    case "checkbox":
      return html`<input type="checkbox" checked=${value === true} onChange=${(/** @type {any} */ e) => set(e.currentTarget.checked)} />`;
    case "select":
    case "status":
      return html`<select onChange=${(/** @type {any} */ e) => set(e.currentTarget.value || null)}>
        ${(type === "select" || !value) && html`<option value="" selected=${!value}>None</option>`}
        ${options.map((o) => html`<option value=${o.name} selected=${o.name === value}>${o.name}</option>`)}
      </select>`;
    case "multi_select": {
      const chosen = Array.isArray(value) ? value.map(String) : [];
      const rest = options.filter((o) => !chosen.includes(o.name));
      return html`${chosen.map(
        (c) => html`<span class="person" key=${c}>${c}
          <button aria-label=${`Remove ${c}`} onClick=${() => set(chosen.filter((x) => x !== c))}>×</button></span>`,
      )}
      ${rest.length > 0 &&
      html`<select value="" onChange=${(/** @type {any} */ e) => e.currentTarget.value && set([...chosen, e.currentTarget.value])}>
        <option value="">Add…</option>
        ${rest.map((o) => html`<option value=${o.name}>${o.name}</option>`)}
      </select>`}`;
    }
    case "date":
      if (value === null || value === undefined || (typeof value === "string" && value.length === 10)) {
        return html`<input type="date" value=${value ?? ""} onChange=${(/** @type {any} */ e) => set(e.currentTarget.value || null)} />
          ${value && html`<button class="mini" onClick=${() => set(null)}>Clear</button>`}`;
      }
      return html`<span class="pval">${shown(value, type, ctx)}</span>`;
    case "number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind="number"
        save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : Number(v))} />`;
    case "rich_text":
    case "url":
    case "email":
    case "phone_number":
      return html`<${TextField} value=${value == null ? "" : String(value)} kind=${type === "url" ? "url" : "text"}
        save=${(/** @type {string} */ v) => set(v.trim() === "" ? null : v)} />`;
    default:
      return html`<span class="pval">${shown(value, type, ctx)}</span>`;
  }
}

/** A text input that saves on blur or Enter. @param {{ value: string, kind: string, save: (v: string) => void }} p */
function TextField({ value, kind, save }) {
  const [v, setV] = useState(value);
  useEffect(() => setV(value), [value]);
  return html`<input type=${kind === "number" ? "number" : "text"} class="ptext" value=${v}
    onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)}
    onBlur=${() => v !== value && save(v)}
    onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && /** @type {HTMLElement} */ (e.currentTarget).blur()} />`;
}

/** The page body: Markdown to edit when the hub can replace it, else to
 * read, with a box to add to its end.
 * @param {{ details: TaskDetails|null, ro: boolean, update: (c: UpdateTaskRequest) => void }} p */
function Body({ details, ro, update }) {
  const body = details?.body;
  const [draft, setDraft] = useState(/** @type {string|null} */ (null));
  // What was saved, shown until the body is read again.
  const [saved, setSaved] = useState(/** @type {string|null} */ (null));
  const [append, setAppend] = useState("");
  useEffect(() => setSaved(null), [body?.version]);
  if (!body) {
    return html`<section class="tbody">
      <h4>Notes</h4>
      <p class="note">${details ? `The page body could not be read: ${details.error ?? "unknown error"}` : "Loading…"}</p>
    </section>`;
  }
  const text = draft ?? saved ?? body.markdown;
  const save = () => {
    if (draft === null) return;
    if (draft !== body.markdown) {
      update({ body: draft, body_version: body.version });
      setSaved(draft);
    }
    setDraft(null);
  };
  if (body.editable && !ro) {
    return html`<section class="tbody">
      <h4>Notes <span class="hint">Markdown</span></h4>
      <textarea class="md" id="task-body" placeholder="Add notes, a checklist (- [ ] …), links…" value=${text}
        onInput=${(/** @type {any} */ e) => setDraft(e.currentTarget.value)}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => (e.metaKey || e.ctrlKey) && e.key === "Enter" && save()}></textarea>
      ${draft !== null &&
      html`<div class="bodyact">
        <button class="mini" onClick=${save}>Save</button>
        <button class="mini" onClick=${() => setDraft(null)}>Revert</button>
      </div>`}
    </section>`;
  }
  return html`<section class="tbody">
    <h4>Notes</h4>
    ${body.markdown.trim() ? html`<pre class="mdread">${body.markdown}</pre>` : html`<p class="note">No notes.</p>`}
    ${body.reason && html`<p class="note">Read-only here: ${body.reason}.${body.truncated ? " Shown in part." : ""}</p>`}
    ${!ro &&
    html`<textarea class="md" id="task-append" placeholder="Add to the end…" value=${append}
        onInput=${(/** @type {any} */ e) => setAppend(e.currentTarget.value)}></textarea>
      ${append.trim() &&
      html`<div class="bodyact"><button class="mini" onClick=${() => {
        update({ append_body: append });
        setAppend("");
      }}>Add</button></div>`}`}
  </section>`;
}
