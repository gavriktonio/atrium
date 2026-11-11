// @ts-check
// Hand off: give a task to an agent in T3 (ADR 0023), on the desktop only.
// Pick the model (Start chat's), the mode (plan first by default) and add a
// note; the app starts the thread, in a new worktree when the project has a
// target in Settings, records it on the hub and sets the task in progress.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { PMark } from "./parts.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").SettingsInfo} SettingsInfo
 * @typedef {import("../types/views").HandoffMode} HandoffMode
 * @typedef {import("../types/views").HandoffStarted} HandoffStarted
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @type {[HandoffMode, string, string][]} */
const MODES = [
  ["plan", "Plan first", "The agent posts a plan and its questions, then waits for you."],
  ["do", "Do it", "The agent works through to a pull request."],
  ["research", "Research", "The agent writes its findings into the task's notes; no code."],
];

/** @param {{ task: TaskItem, ctx: Ctx, onClose: () => void, onStarted: (s: HandoffStarted) => void }} p */
export function Handoff({ task: t, ctx, onClose, onStarted }) {
  const { m } = ctx;
  const P = m.project(t.project);
  const [info, setInfo] = useState(/** @type {SettingsInfo|null} */ (null));
  const [model, setModel] = useState("");
  const [mode, setMode] = useState(/** @type {HandoffMode} */ ("plan"));
  const [note, setNote] = useState("");
  const [tools, setTools] = useState(false);
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.settings().then(
      (s) => {
        setInfo(s);
        setModel(s.settings.chat.models.some((x) => x.label === s.settings.chat.default_model) ? s.settings.chat.default_model : s.settings.chat.models[0]?.label ?? "");
      },
      (e) => setError(message(e)),
    );
  }, []);
  const chat = info?.settings.chat;
  const target = info?.settings.handoff.targets.find((x) => x.project === t.project);
  const picked = chat?.models.find((x) => x.label === model);
  const where = !info
    ? "…"
    : target
      ? html`<code>${target.path}</code> · a new worktree from <code>${target.base}</code>`
      : html`<code>${chat?.t3.project}</code> · no worktree. Set a folder for ${P.name} in Settings to work in its repository.`;
  const start = async () => {
    if (!model || busy) return;
    setBusy(true);
    setError(null);
    try {
      const done = await api.handoff({
        task_ref: t.ref, model, mode, note,
        t3_tools: picked?.lite_provider ? tools : true,
        project_name: t.project ? P.name : null,
      });
      onStarted(done);
      onClose();
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };
  return html`<div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && !busy && onClose()}>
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
      <div class="hh"><span class="caps faint">Hand off to T3</span>
        <b class="ell">${t.title || "Untitled"}</b>
        <span class="faint small"><${PMark} m=${m} id=${t.project} /> ${t.project ? P.name : "No project"}${t.key ? ` · ${t.key}` : ""}</span></div>
      <dl class="props">
        <dt class="caps">Agent</dt>
        <dd><div class="seg">${(chat?.models ?? []).map((x) => html`<button key=${x.label} class=${x.label === model ? "on" : ""} aria-pressed=${x.label === model} onClick=${() => setModel(x.label)}>${x.label}</button>`)}</div>
          ${picked?.lite_provider && html`<label class="faint small"><input type="checkbox" checked=${tools} onChange=${(/** @type {any} */ e) => setTools(e.currentTarget.checked)} /> T3 tools</label>`}</dd>
        <dt class="caps">Mode</dt>
        <dd><div class="seg">${MODES.map(([v, l]) => html`<button key=${v} class=${v === mode ? "on" : ""} aria-pressed=${v === mode} onClick=${() => setMode(v)}>${l}</button>`)}</div>
          <span class="faint small">${MODES.find(([v]) => v === mode)?.[2]}</span></dd>
        <dt class="caps">Where</dt>
        <dd class="small">${where}</dd>
      </dl>
      <textarea class="mdedit" id="ho-note" rows="3" placeholder="A note for the agent (optional)" value=${note}
        ref=${(/** @type {HTMLTextAreaElement|null} */ el) => el && !el.dataset.f && ((el.dataset.f = "1"), el.focus())}
        onInput=${(/** @type {any} */ e) => setNote(e.currentTarget.value)}></textarea>
      <div class="hint">The agent gets the task and its notes, asks its questions in the thread, and asks you before it marks the task done. The task is set in progress.</div>
      ${error && html`<div class="err" role="alert">${error}</div>`}
      <div class="actions">
        <span class="hint khint" style="margin:0 auto 0 0">⌘↵ starts · esc closes</span>
        <button class="btn quiet" disabled=${busy} onClick=${onClose}>Cancel</button>
        <button class="btn primary" disabled=${!model || busy} onClick=${start}>${busy ? "Starting…" : "Start in T3"}</button>
      </div>
    </div>
  </div>`;
}
