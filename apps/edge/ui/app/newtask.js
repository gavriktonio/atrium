// @ts-check
// New task: one typed line fills the fields as you type (`by fri`, `+3d`,
// `!high`, `@ana`, `#project`); a field set by hand keeps its word in the
// title. Below it the page body is written with the block editor
// (notes.js). The task is created at once (tasks.create, through the
// hub's outbox) and pinned under "Just added".

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { dueLabel, parseQuick, PRIORITY } from "./format.js";
import { BodyEditor } from "./notes.js";
import { Avatars, ICON, PMark, PriBars, TOUCH } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {import("../types/views").Priority} Priority
 * @typedef {import("../types/views").CreateTaskRequest} CreateTaskRequest
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./menu.js").Draft} Draft
 * @typedef {{ status?: TaskStatus, project?: string, who?: string, priority?: Priority, due?: string, mine?: boolean }} Preset
 */

/**
 * The project a new task goes to when nothing says: the one in Settings,
 * unless the project filter leaves it out; then the first one it shows.
 * @param {Ctx} ctx @param {Preset} preset @param {string|null} page
 */
export function defaultProject(ctx, preset, page) {
  const { m } = ctx;
  const can = m.live.filter((p) => p.writable);
  if (preset.project && can.some((p) => p.id === preset.project)) return preset.project;
  if (page && can.some((p) => p.id === page)) return page;
  const set = /** @type {string} */ (ctx.ui.newTo ?? "");
  if (set && can.some((p) => p.id === set) && m.inFocus(set)) return set;
  return (can.find((p) => m.inFocus(p.id)) ?? can[0])?.id ?? null;
}

/**
 * @param {{ ctx: Ctx, preset: Preset, page: string|null, onClose: () => void, onCreate: (req: CreateTaskRequest, project: string) => Promise<void> }} p
 */
export function NewTask({ ctx, preset, page, onClose, onCreate }) {
  const { m } = ctx;
  const ref = useRef(/** @type {HTMLInputElement|null} */ (null));
  const [raw, setRaw] = useState("");
  const [body, setBody] = useState("");
  const [edited, setEdited] = useState(/** @type {Set<string>} */ (new Set()));
  const [hand, setHand] = useState(/** @type {Partial<Draft>} */ ({}));
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const [busy, setBusy] = useState(false);
  useEffect(() => ref.current?.focus(), []);
  const baseProject = defaultProject(ctx, preset, page);
  const q = parseQuick(raw, m.today, {
    projects: m.live.filter((p) => p.writable).map((p) => ({ id: p.id, name: p.name })),
    people: [...new Set(m.live.flatMap((p) => p.people))].map((id) => ({ id, name: m.person(id) })),
    skip: new Set([...edited].map((f) => ({ project: "pr", due: "d", priority: "p", assignees: "a" })[f] ?? f)),
  });
  const project = hand.project ?? q.pr ?? baseProject;
  const P = m.project(project);
  // Made from a list of your own tasks, a task in a project with people is yours.
  const mineList = preset.mine !== false;
  const baseWho = preset.who && preset.who !== "-" ? [preset.who] : mineList && m.me && P.people.includes(m.me) ? [m.me] : [];
  /** @type {Draft} */
  const d = {
    project,
    due: hand.due !== undefined ? hand.due : q.d ?? preset.due ?? null,
    priority: hand.priority !== undefined ? hand.priority : q.p ?? preset.priority ?? null,
    assignees: (hand.assignees ?? (q.a ? q.a : baseWho)).filter((a) => P.people.includes(a)),
  };
  const draft = {
    value: d,
    /** @param {Partial<Draft>} c */
    set: (c) => {
      setHand({ ...hand, ...c });
      setEdited(new Set([...edited, ...Object.keys(c)]));
    },
  };
  const title = q.t;
  const read = raw.trim() && title !== raw.trim();
  /** @param {string} kind */
  const menu = (kind) => (/** @type {Event} */ e) => ctx.menu({ kind, at: /** @type {HTMLElement} */ (e.currentTarget), draft, noClear: false });
  const create = async () => {
    if (!title.trim() || !project || busy) return;
    setBusy(true);
    try {
      /** @type {CreateTaskRequest} */
      const req = { title: title.trim(), project, assignees: d.assignees };
      if (d.due) req.due = d.due;
      if (d.priority) req.priority = d.priority;
      if (preset.status && preset.status !== "todo") req.status = preset.status;
      if (body.trim()) req.body = body;
      await onCreate(req, project);
      onClose();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };
  // A tap beside the sheet closes it, unless that would lose what was typed.
  const outside = () => (raw.trim() || body.trim() ? ctx.toast("Tap Cancel to discard what you typed.") : onClose());
  return html`<div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && outside()}>
    <div class="sheetbox" role="dialog" aria-label="New task"
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          onClose();
        } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
          e.preventDefault();
          create();
        }
      }}>
      <input class="ttl" id="nt-title" ref=${ref} placeholder="What needs doing?" value=${raw} autocomplete="off" spellcheck=${TOUCH}
        autocapitalize="sentences" enterkeyhint="done"
        onInput=${(/** @type {any} */ e) => setRaw(e.currentTarget.value)}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if (e.key === "Enter" && !e.isComposing) {
            e.preventDefault();
            create();
          } else if (e.key === "ArrowDown" || (e.key === "Tab" && !e.shiftKey)) {
            const first = /** @type {HTMLElement|null} */ (document.querySelector("#nt-body [data-b], #nt-body [data-p]"));
            if (first) {
              e.preventDefault();
              first.focus();
            }
          }
        }} />
      <${BodyEditor} id="nt-body" value="" onChange=${setBody} ctx=${ctx} placeholder="Add details, a checklist, links… Type / for blocks" />
      <div class="actions">
        <button class="pill" onClick=${menu("t-pr")}><${PMark} m=${m} id=${project} />${project ? P.name : "Choose a project"}${ICON.down}</button>
        <button class=${`pill${d.due ? "" : " ghost"}`} onClick=${menu("t-due")}>${d.due ? dueLabel(d.due, m.today) : "No date"}${ICON.down}</button>
        <button class=${`pill${d.priority ? "" : " ghost"}`} onClick=${menu("t-pri")}><${PriBars} p=${d.priority} />${PRIORITY[d.priority ?? "none"]}${ICON.down}</button>
        ${P.people.length > 0 &&
        html`<button class=${`pill${d.assignees.length ? "" : " ghost"}`} onClick=${menu("t-who")}>
          ${d.assignees.length ? html`<${Avatars} ids=${d.assignees} m=${m} />${d.assignees.map(m.first).join(", ")}` : "Assign"}${ICON.down}</button>`}
      </div>
      <div class="hint">${read
        ? html`Title: <b>${title}</b>. The rest filled the fields above.`
        : html`Write it in one line: <code>by fri</code> <code>tomorrow</code> <code>+3d</code> <code>!high</code> <code>@${m.first(P.people.find((x) => x !== m.me) ?? m.me ?? "name").toLowerCase()}</code> <code>#${(P.name || "project").split(/\s+/)[0].toLowerCase()}</code> fill the fields as you type.`}</div>
      ${error && html`<div class="err" role="alert">${error}</div>`}
      <div class="actions">
        <span class="hint khint" style="margin:0 auto 0 0">↵ in the title or ⌘↵ creates · esc closes</span>
        <button class="btn quiet" onClick=${onClose}>Cancel</button>
        <button class="btn primary" disabled=${!title.trim() || !project || busy} onClick=${create}>Create task</button>
      </div>
    </div>
  </div>`;
}
