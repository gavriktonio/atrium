// @ts-check
// The capture form. The Rust side owns the state (`Form` in flow.rs): we
// read it with `get_form` on load and on every `form` event, fill in the
// fields the user has not touched, and send the result back with `submit`.

/**
 * @typedef {{ connector: string, account: string, container_id: string }} ContainerRef
 * @typedef {{ field: string, value: any, confidence: number, reason?: string|null, alternatives: any[] }} FieldGuess
 * @typedef {{ title: string, target?: ContainerRef|null, status?: string|null, priority?: string|null,
 *   due?: string|null, project?: string|null, assignees: string[], body?: string|null, source_link?: string|null }} TaskDraft
 * @typedef {{ id: string, action: { action: string } & TaskDraft, guesses: FieldGuess[] }} Suggestion
 * @typedef {{ id: string, name: string, targets: ContainerRef[], people?: string[] }} ProjectOption
 * @typedef {{ target: ContainerRef, name: string, project?: string|null }} TargetOption
 * @typedef {{ projects: ProjectOption[], targets: TargetOption[], people: {id: string, name: string}[], me?: string|null }} FormOptions
 * @typedef {{ selection: string, context_before?: string|null, context_after?: string|null, app_name?: string|null,
 *   window_title?: string|null, url?: string|null, method: string }} Capture
 * @typedef {{ id: string, capture: Capture, options: FormOptions|null, suggestion: Suggestion|null,
 *   phase: "guessing"|"ready"|"offline", note: string|null, hotkey: string, review: boolean,
 *   refused: string|null }} Form
 */

// @ts-ignore: injected by Tauri (app.withGlobalTauri).
const tauri = window.__TAURI__;
const invoke = tauri.core.invoke;

/** @param {string} id */
const $ = (id) => /** @type {any} */ (document.getElementById(id));

/** @type {Form|null} */
let form = null;
/** Fields the user changed in the current form; guesses never overwrite them. */
let touched = new Set();
let busy = false;

/** @param {ContainerRef} c */
const key = (c) => `${c.connector}:${c.account}/${c.container_id}`;

/** @param {HTMLSelectElement} select @param {string[][]} options `[value, label]` pairs */
function fillSelect(select, options) {
  const current = select.value;
  select.replaceChildren(
    ...options.map(([value, label]) => {
      const o = document.createElement("option");
      o.value = value;
      o.textContent = label;
      return o;
    }),
  );
  if (options.some(([v]) => v === current)) select.value = current;
}

/** @param {string} field @param {string} value */
function setField(field, value) {
  const el = $(field);
  if (!el || touched.has(field)) return;
  if (el.tagName === "SELECT" && ![...el.options].some((/** @type {any} */ o) => o.value === value)) return;
  el.value = value;
}

function targetLabel(/** @type {TargetOption} */ t) {
  return t.project ? `${t.project} · ${t.name}` : `${t.name} (${t.target.account})`;
}

function labelFor(/** @type {string} */ field, /** @type {any} */ value) {
  const o = form?.options;
  if (value === null || value === undefined || value === "") return "none";
  if (field === "project") return o?.projects.find((p) => p.id === value)?.name ?? value;
  if (field === "assignees") return o?.people.find((p) => p.id === value)?.name ?? value;
  if (field === "target") {
    const t = o?.targets.find((t) => key(t.target) === value);
    return t ? targetLabel(t) : value;
  }
  return String(value);
}

function renderOptions() {
  const o = form?.options;
  fillSelect($("project"), [["", "No project"], ...(o?.projects ?? []).map((p) => [p.id, p.name])]);
  fillSelect($("target"), (o?.targets ?? []).map((t) => [key(t.target), targetLabel(t)]));
}

function selectedProject() {
  return form?.options?.projects.find((p) => p.id === $("project").value);
}

/** Only the selected project's assignable people; disabled without one. */
function renderAssignees() {
  const o = form?.options;
  const project = selectedProject();
  const select = $("assignee");
  const ids = project?.people ?? [];
  const people = ids
    .map((id) => o?.people.find((p) => p.id === id) ?? { id, name: id })
    .sort((a, b) => Number(b.id === o?.me) - Number(a.id === o?.me));
  if (!project) fillSelect(select, [["", "Choose a project first"]]);
  else if (!people.length) fillSelect(select, [["", "Nobody can be assigned here"]]);
  else {
    fillSelect(select, [
      ["", "Unassigned"],
      ...people.map((p) => [p.id, p.id === o?.me ? `${p.name} (me)` : p.name]),
    ]);
  }
  select.disabled = !people.length;
  setField("assignee", form?.suggestion?.action.assignees?.[0] ?? "");
  // Assignee suggestions outside the project cannot be picked.
  for (const b of document.querySelectorAll('[data-alts="assignees"] .alt')) {
    /** @type {any} */ (b).hidden = !ids.includes(/** @type {any} */ (b).dataset.value);
  }
}

/** The project's default database, unless the user picked one, and its people. */
function followProject() {
  const project = selectedProject();
  if (project?.targets.length) setField("target", key(project.targets[0]));
  renderAssignees();
}

function renderGuesses() {
  for (const el of document.querySelectorAll("[data-hint]")) el.textContent = "";
  for (const el of document.querySelectorAll("[data-alts]")) el.replaceChildren();
  for (const g of form?.suggestion?.guesses ?? []) {
    const hint = document.querySelector(`[data-hint="${g.field}"]`);
    if (hint && g.reason) {
      hint.textContent = g.reason;
      hint.classList.toggle("low", g.confidence < 0.5);
      hint.setAttribute("title", `confidence ${Math.round(g.confidence * 100)}%`);
    }
    const alts = document.querySelector(`[data-alts="${g.field}"]`);
    if (!alts) continue;
    const input = g.field === "assignees" ? "assignee" : g.field;
    for (const alt of g.alternatives.slice(0, 3)) {
      // Assignee alternatives are lists of people; the form takes one.
      const one = Array.isArray(alt) ? alt[0] : alt;
      const value = one && typeof one === "object" ? key(one) : String(one ?? "");
      const b = document.createElement("button");
      b.type = "button";
      b.className = "alt";
      b.dataset.value = value;
      b.textContent = labelFor(g.field, value);
      b.addEventListener("click", () => {
        touched.delete(input);
        setField(input, value);
        touched.add(input);
        if (input === "project") followProject();
      });
      alts.append(b);
    }
  }
}

function renderDefaults() {
  if (!form) return;
  const d = form.suggestion?.action;
  const firstLine = form.capture.selection.split("\n").map((l) => l.trim()).find(Boolean) ?? "";
  setField("title", d?.title || firstLine);
  setField("project", d?.project ?? "");
  if (d?.target) {
    setField("target", key(d.target));
    renderAssignees();
  } else followProject();
  setField("priority", d?.priority ?? "");
  setField("due", d?.due ?? "");
  setField("notes", d?.body ?? "");
  $("notes-hint").textContent =
    d?.body && !touched.has("notes") && !form.refused ? "written from the context" : "";
}

function renderStatus() {
  const status = $("status");
  status.className = "status";
  if (!form) return;
  if (form.phase === "guessing") {
    status.classList.add("guessing");
    status.textContent = "Guessing the details…";
  } else if (form.phase === "offline") {
    status.classList.add("offline");
    status.textContent = "Hub unreachable: Submit saves this here and sends it later.";
    status.title = form.note ?? "";
  } else if (form.refused) {
    status.classList.add("offline");
    status.textContent = `Your offline draft was refused: ${form.refused}`;
    status.title = "";
  } else {
    status.textContent = form.note ? `No guesses: ${form.note}` : "";
    status.title = "";
  }
  $("later").hidden = !!form.review;
  $("dismiss").hidden = false;
}

function renderSource() {
  if (!form) return;
  const c = form.capture;
  const from = [c.app_name, c.window_title].filter(Boolean).join(" · ");
  $("source-label").textContent = from ? `Captured from ${from}` : "Captured text";
  $("before").textContent = c.context_before ? `…${c.context_before}` : "";
  $("selection").textContent = c.selection || "(nothing selected)";
  $("after").textContent = c.context_after ? `${c.context_after}…` : "";
  $("url").textContent = c.url ?? "";
}

/** @param {Form|null} next */
function render(next) {
  if (!next || next.id !== form?.id) {
    touched = new Set();
    $("error").hidden = true;
    for (const id of ["title", "due", "notes"]) $(id).value = "";
  }
  form = next;
  $("empty").hidden = !!form;
  $("form").hidden = !form;
  if (!form) return;
  renderOptions();
  renderGuesses();
  renderDefaults();
  renderStatus();
  renderSource();
  if (!touched.has("title")) $("title").focus();
}

/** @returns {TaskDraft} */
function draft() {
  const targets = form?.options?.targets ?? [];
  const target = targets.find((t) => key(t.target) === $("target").value)?.target ?? null;
  const s = form?.suggestion?.action;
  // The hub adds the captured text below the notes.
  return {
    title: $("title").value.trim(),
    target,
    // Every task has a status; the form has no field for it.
    status: "todo",
    priority: $("priority").value || null,
    due: $("due").value || null,
    project: $("project").value || null,
    assignees: !$("assignee").disabled && $("assignee").value ? [$("assignee").value] : [],
    body: $("notes").value.trim() || null,
    source_link: s?.source_link ?? null,
  };
}

/** @param {string} msg */
function showError(msg) {
  $("error").textContent = msg;
  $("error").hidden = false;
}

/** @param {() => Promise<any>} fn */
async function run(fn) {
  if (busy) return;
  busy = true;
  for (const id of ["submit", "later", "dismiss"]) $(id).disabled = true;
  try {
    await fn();
  } catch (e) {
    showError(String(e));
  } finally {
    busy = false;
    for (const id of ["submit", "later", "dismiss"]) $(id).disabled = false;
  }
}

$("form").addEventListener("submit", (/** @type {Event} */ e) => {
  e.preventDefault();
  const d = draft();
  if (!d.title) return showError("Give the task a title.");
  if (!d.target) {
    return showError(
      form?.options?.targets.length
        ? "Choose a task database."
        : "No task databases known yet: connect to the hub once, or use Save for later.",
    );
  }
  $("error").hidden = true;
  run(() => invoke("submit", { draft: d }));
});
$("later").addEventListener("click", () => run(() => invoke("save_for_later")));
$("debug").addEventListener("click", async () => {
  const b = $("debug");
  b.textContent = "Copying…";
  try {
    // @ts-ignore: from clipboard.js
    await copyText(invoke("debug_context"));
    b.textContent = "Copied";
  } catch (e) {
    b.textContent = "Not copied";
    b.title = String(e);
  }
  setTimeout(() => (b.textContent = "Debug context"), 1500);
});
$("dismiss").addEventListener("click", () => run(() => invoke("dismiss")));

for (const id of ["title", "project", "target", "assignee", "priority", "due", "notes"]) {
  $(id).addEventListener("input", () => touched.add(id));
}
$("project").addEventListener("change", followProject);

document.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
    e.preventDefault();
    $("form").requestSubmit();
  } else if (e.key === "Escape") {
    e.preventDefault();
    invoke("close_form");
  }
});

if (!navigator.platform.startsWith("Mac")) $("submit").querySelector("kbd").textContent = "Ctrl+↩";

tauri.event.listen("form", (/** @type {{ payload: Form|null }} */ e) => render(e.payload));
invoke("get_form").then(render);
