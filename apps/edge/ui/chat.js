// @ts-check
// The chat popup. The Rust side owns the capture (`ChatForm` in chat.rs): we
// read it with `get_chat` on load and on every `chat` event, and send the
// model, surface and instructions back with `start_chat`.

/**
 * @typedef {{ label: string, provider: string, model: string, lite_provider?: string }} ChatModel
 * @typedef {{ id: string, label: string, available: boolean }} SurfaceOption
 * @typedef {{ selection: string, context_before?: string|null, context_after?: string|null, app_name?: string|null,
 *   window_title?: string|null, url?: string|null }} Capture
 * @typedef {{ id: string, capture: Capture, models: ChatModel[], default_model: string,
 *   surfaces: SurfaceOption[], hotkey: string }} ChatForm
 */

// @ts-ignore: injected by Tauri (app.withGlobalTauri).
const tauri = window.__TAURI__;
const invoke = tauri.core.invoke;

/** @param {string} id */
const $ = (id) => /** @type {any} */ (document.getElementById(id));

/** The last model, surface and T3 tools choice, so the next chat starts there. */
const LAST = "atrium.chat.last";

/** @type {ChatForm|null} */
let form = null;
let busy = false;

/** @returns {{ model?: string, surface?: string, t3Tools?: boolean }} */
function last() {
  try {
    return JSON.parse(localStorage.getItem(LAST) ?? "{}");
  } catch {
    return {};
  }
}

/** @param {{ model: string, surface: string, t3Tools: boolean }} value */
function remember(value) {
  try {
    localStorage.setItem(LAST, JSON.stringify(value));
  } catch {
    // Only a convenience.
  }
}

/** @param {HTMLSelectElement} select @param {{ value: string, label: string, title?: string, disabled?: boolean }[]} options */
function fillSelect(select, options) {
  select.replaceChildren(
    ...options.map((opt) => {
      const o = document.createElement("option");
      o.value = opt.value;
      o.textContent = opt.label;
      if (opt.title) o.title = opt.title;
      o.disabled = !!opt.disabled;
      return o;
    }),
  );
}

/** @param {HTMLSelectElement} select @param {string|undefined} value */
function pick(select, value) {
  const o = [...select.options].find((o) => o.value === value && !o.disabled);
  if (o) select.value = o.value;
}

/** The switch only applies to models with a lite provider; the others always get T3's tools. */
function renderTools() {
  if (!form) return;
  const model = form.models.find((m) => m.label === $("model").value);
  const optional = !!model?.lite_provider;
  $("t3-tools").disabled = !optional;
  if (!optional) $("t3-tools").checked = true;
  else if ($("t3-tools").dataset.choice) $("t3-tools").checked = $("t3-tools").dataset.choice === "on";
  $("tools-note").textContent = !optional
    ? "always on for this model"
    : $("t3-tools").checked
      ? `other threads, previews, PRs (${model.provider}; slower on a local model)`
      : `off: Pi's own tools only (${model.lite_provider})`;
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

/** @param {ChatForm|null} next */
function render(next) {
  const fresh = !next || next.id !== form?.id;
  form = next;
  $("empty").hidden = !!form;
  $("form").hidden = !form;
  if (!form || !fresh) return;
  $("error").hidden = true;
  $("instructions").value = "";
  fillSelect(
    $("model"),
    form.models.map((m) => ({ value: m.label, label: m.label, title: `${m.provider} · ${m.model}` })),
  );
  fillSelect(
    $("surface"),
    form.surfaces.map((s) => ({
      value: s.id,
      label: s.available ? s.label : `${s.label}: not set up yet`,
      disabled: !s.available,
    })),
  );
  const prev = last();
  pick($("model"), form.default_model);
  pick($("model"), prev.model);
  pick($("surface"), prev.surface);
  $("t3-tools").dataset.choice = prev.t3Tools ? "on" : "off";
  renderTools();
  renderSource();
  $("instructions").focus();
}

/** @param {string} msg */
function showError(msg) {
  $("error").textContent = msg;
  $("error").hidden = false;
}

$("form").addEventListener("submit", async (/** @type {Event} */ e) => {
  e.preventDefault();
  if (busy || !form) return;
  const request = {
    model: $("model").value,
    surface: $("surface").value,
    instructions: $("instructions").value,
    t3_tools: $("t3-tools").checked,
  };
  busy = true;
  $("submit").disabled = true;
  $("error").hidden = true;
  $("status").className = "status guessing";
  $("status").textContent = "Starting…";
  try {
    await invoke("start_chat", { request });
    remember({ model: request.model, surface: request.surface, t3Tools: $("t3-tools").dataset.choice === "on" });
  } catch (err) {
    showError(String(err));
  } finally {
    busy = false;
    $("submit").disabled = false;
    $("status").className = "status";
    $("status").textContent = "";
  }
});
$("model").addEventListener("change", renderTools);
$("t3-tools").addEventListener("change", () => {
  $("t3-tools").dataset.choice = $("t3-tools").checked ? "on" : "off";
  renderTools();
});
$("cancel").addEventListener("click", () => invoke("close_chat"));

document.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
    e.preventDefault();
    $("form").requestSubmit();
  } else if (e.key === "Escape") {
    e.preventDefault();
    invoke("close_chat");
  }
});

if (!navigator.platform.startsWith("Mac")) $("submit").querySelector("kbd").textContent = "Ctrl+↩";

tauri.event.listen("chat", (/** @type {{ payload: ChatForm|null }} */ e) => render(e.payload));
invoke("get_chat").then(render);
