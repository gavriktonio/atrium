// @ts-check
// The "Test capture" window: lists this session's probe reports, newest
// first. Copy takes the results rows and, for each capture, the full text
// the model gets (rendered by the hub), for analysis.

/** @typedef {{ app: string, text: string, row: string, payload: object|null }} ProbeReport */

// @ts-ignore: injected by Tauri (app.withGlobalTauri).
const tauri = window.__TAURI__;
const invoke = tauri.core.invoke;

/** @param {string} id */
const $ = (id) => /** @type {any} */ (document.getElementById(id));

/** @type {ProbeReport[]} */
let reports = [];

/** @param {ProbeReport[]} list */
function render(list) {
  reports = list;
  const items = [...list].reverse().map((r) => {
    const box = document.createElement("section");
    box.className = "report";
    const h = document.createElement("h2");
    h.textContent = r.app;
    const pre = document.createElement("pre");
    pre.textContent = r.text;
    box.append(h, pre);
    return box;
  });
  $("reports").replaceChildren(...items);
  $("copy").disabled = !list.length;
}

$("again").addEventListener("click", () => invoke("test_again"));
$("clear").addEventListener("click", () => invoke("clear_probes"));
$("copy").addEventListener("click", async () => {
  $("copied").textContent = "Copying…";
  try {
    // @ts-ignore: from clipboard.js
    await copyText(invoke("copy_probes"));
    $("copied").textContent = `Copied ${reports.length} capture(s) with what the model gets.`;
  } catch (e) {
    $("copied").textContent = `Not copied: ${e}`;
  }
});

tauri.event.listen("probe", (/** @type {{ payload: ProbeReport[] }} */ e) => render(e.payload));
invoke("get_probes").then(render);
