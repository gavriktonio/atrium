// @ts-check
// Hand off: give a task to an agent in T3 (ADR 0023, 0025), from any device.
// Pick the machine (this one by default, else the one used last), where on
// it the agent works (the project's repository when that machine has it, or
// No project), the model (that machine's), the mode (plan first by default)
// and a note. This machine starts the thread itself; another one gets it
// through the hub. The thread is recorded on the hub and the task set in
// progress.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { PMark } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").InboxItem} InboxItem
 * @typedef {import("../types/views").HandoffMode} HandoffMode
 * @typedef {import("../types/views").HandoffStarted} HandoffStarted
 * @typedef {import("../types/views").HandoffMachines} HandoffMachines
 * @typedef {import("../types/views").HandoffMachine} HandoffMachine
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @type {[HandoffMode, string, string][]} */
const MODES = [
  ["plan", "Plan first", "The agent posts a plan and its questions, then waits for you."],
  ["do", "Do it", "The agent works through to a pull request."],
  ["research", "Research", "The agent writes its findings into the task's notes; no code."],
];

/**
 * The popup, for a task or for an inbox item (ADR 0030). An item gets no
 * mode and no place: its agent works in No project, applies the item with
 * the changes asked for, and nothing else.
 * @param {{ task?: TaskItem, item?: InboxItem, ctx: Ctx, onClose: () => void, onStarted: (s: HandoffStarted) => void }} p
 */
export function Handoff({ task, item, ctx, onClose, onStarted }) {
  const { m } = ctx;
  const t = task ?? /** @type {TaskItem} */ ({ ref: "", title: item?.title ?? "", project: projectOfItem(m, item) });
  const isNote = item?.kind === "meeting_note";
  const again = isNote && !!item?.steps?.processed_at;
  const P = m.project(t.project);
  const [info, setInfo] = useState(/** @type {HandoffMachines|null} */ (null));
  const [machineId, setMachineId] = useState("");
  const [inRepo, setInRepo] = useState(true);
  const [model, setModel] = useState("");
  const [mode, setMode] = useState(/** @type {HandoffMode} */ ("plan"));
  const [note, setNote] = useState("");
  const [tools, setTools] = useState(false);
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const [busy, setBusy] = useState(false);
  const [defaultModel, setDefaultModel] = useState("");
  useEffect(() => {
    const settings = api.settings().then((s) => s.settings.chat.default_model, () => "");
    Promise.all([api.handoffMachines(item ? null : t.project ?? null), settings]).then(
      ([r, def]) => {
        setInfo(r);
        setDefaultModel(def);
        // The machine you are on, else the one used last (the hub lists
        // online ones first, most recently used first).
        const first = r.machines.find((x) => x.id === r.this) ?? r.machines.find((x) => x.online);
        if (first) pick(first, def);
        if (!r.machines.some((x) => x.online)) setError(r.error ?? "No machine with the Atrium app and T3 is online.");
      },
      (e) => setError(message(e)),
    );
  }, []);
  /** @param {HandoffMachine} x @param {string} [def] */
  const pick = (x, def = defaultModel) => {
    setMachineId(x.id);
    const labels = x.models.map((y) => y.label);
    setModel((cur) => (labels.includes(cur) ? cur : labels.includes(def) ? def : labels[0] ?? ""));
    setInRepo(true);
  };
  const machine = info?.machines.find((x) => x.id === machineId);
  const repo = info?.repo ?? null;
  const place = repo && machine ? machine.places.filter((x) => x.repo === repo.repo).sort((a, b) => a.path.length - b.path.length)[0] : undefined;
  const useRepo = !!place && inRepo;
  const picked = machine?.models.find((x) => x.label === model);
  const here = machine && machine.id === info?.this;
  const where = !info
    ? "…"
    : !machine
      ? "No machine"
      : html`${place && html`<div class="seg"><button class=${useRepo ? "on" : ""} aria-pressed=${useRepo} onClick=${() => setInRepo(true)}>Repository</button><button class=${useRepo ? "" : "on"} aria-pressed=${!useRepo} onClick=${() => setInRepo(false)}>No project</button></div>`}
        ${useRepo && place && repo
          ? html`<code>${place.path}</code> · a new worktree from <code>${repo.base}</code>`
          : html`No project · no worktree.${!place && t.project ? ` ${repo ? `${machine.label} has no T3 project for ${repo.repo}.` : `Set a repository for ${P.name} in Settings to work in it.`}` : ""}`}`;
  const start = async () => {
    if (!model || busy) return;
    setBusy(true);
    setError(null);
    try {
      if (item) {
        onStarted(await api.handoffItem({ item: item.id, model, comment: note, t3_tools: picked?.lite ? tools : true, machine: machineId || null }));
        onClose();
        return;
      }
      const done = await api.handoff({
        task_ref: t.ref, model, mode, note,
        t3_tools: picked?.lite ? tools : true,
        project_name: t.project ? P.name : null,
        machine: machineId || null,
        repo: useRepo && repo ? repo.repo : null,
      });
      onStarted(done);
      onClose();
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };
  return html`<div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && !busy && (note.trim() ? ctx.toast("Tap Cancel to discard your note.") : onClose())}>
    <div class="sheetbox handoff" role="dialog" aria-label="Hand off to T3"
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          if (!busy) onClose();
        } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
          e.preventDefault();
          start();
        }
      }}>
      <div class="hh"><span class="caps faint">${isNote ? (again ? "Process again with an agent in T3" : "Process with an agent in T3") : "Hand off to T3"}</span>
        <b class="ell">${t.title || "Untitled"}</b>
        <span class="faint small"><${PMark} m=${m} id=${t.project} /> ${isNote ? "Meeting note" : item ? `Inbox item · ${t.project ? P.name : "no project"}` : t.project ? P.name : "No project"}${t.key ? ` · ${t.key}` : ""}</span></div>
      <dl class="props">
        <dt class="caps">Machine</dt>
        <dd><div class="seg">${(info?.machines ?? []).map((x) => html`<button key=${x.id} class=${x.id === machineId ? "on" : ""} aria-pressed=${x.id === machineId} disabled=${!x.online}
              title=${x.online ? (x.id === info?.this ? "This machine" : `Last used ${x.active_at ?? "–"}`) : "Offline"} onClick=${() => pick(x)}>${x.id === info?.this ? "This machine" : x.label}${x.online ? "" : " · offline"}</button>`)}</div></dd>
        <dt class="caps">Agent</dt>
        <dd><div class="seg">${(machine?.models ?? []).map((x) => html`<button key=${x.label} class=${x.label === model ? "on" : ""} aria-pressed=${x.label === model} onClick=${() => setModel(x.label)}>${x.label}</button>`)}</div>
          ${picked?.lite && html`<label class="faint small"><input type="checkbox" checked=${tools} onChange=${(/** @type {any} */ e) => setTools(e.currentTarget.checked)} /> T3 tools</label>`}</dd>
        ${!item && html`<dt class="caps">Mode</dt>
        <dd><div class="seg">${MODES.map(([v, l]) => html`<button key=${v} class=${v === mode ? "on" : ""} aria-pressed=${v === mode} onClick=${() => setMode(v)}>${l}</button>`)}</div>
          <span class="faint small">${MODES.find(([v]) => v === mode)?.[2]}</span></dd>
        <dt class="caps">Where</dt>
        <dd class="small">${where}</dd>`}
      </dl>
      ${item && html`<div class="caps faint">${isNote ? "Anything to look out for" : "What should change"}</div>`}
      <textarea class="mdedit" id="ho-note" rows="3" placeholder=${isNote ? "e.g. Only my actions, not the team's (optional)" : item ? "e.g. Make it due Thursday, and put the address in the notes" : "A note for the agent (optional)"} value=${note}
        ref=${(/** @type {HTMLTextAreaElement|null} */ el) => el && !el.dataset.f && ((el.dataset.f = "1"), el.focus())}
        onInput=${(/** @type {any} */ e) => setNote(e.currentTarget.value)}></textarea>
      <div class="hint">${isNote
        ? again
          ? "An agent reads the note afresh and adds one item per action under it, next to the earlier ones. A done note comes back to the Inbox until it is finished; follow the agent in T3."
          : "An agent reads the note and adds one item per action under it, then ticks Process. The note stays in the Inbox; follow the agent in T3."
        : item
        ? "An agent applies this item with the changes you ask for, then marks it done. It leaves the Inbox once the thread has started; follow it in T3."
        : "The agent gets the task and its notes, asks its questions in the thread, and asks you before it marks the task done. The task is set in progress."}${machine && !here ? ` ${machine.label} starts it; you get a note when it has.` : ""}</div>
      ${error && html`<div class="err" role="alert">${error}</div>`}
      <div class="actions">
        <span class="hint khint" style="margin:0 auto 0 0">⌘↵ starts · esc closes</span>
        <button class="btn quiet" disabled=${busy} onClick=${onClose}>Cancel</button>
        <button class="btn primary" disabled=${!model || !machine?.online || busy} onClick=${start}>${busy ? "Starting…" : here ? "Start in T3" : `Start on ${machine?.label ?? "…"}`}</button>
      </div>
    </div>
  </div>`;
}

/** The project an inbox item is about, if it names one. @param {import("./model.js").Model} m @param {InboxItem|undefined} item @returns {string|null} */
function projectOfItem(m, item) {
  const a = item?.action;
  if (a?.action === "create_task" || a?.action === "create_event") return a.project ?? null;
  if (a?.action === "update_task") return m.task(a.task)?.project ?? null;
  return null;
}
