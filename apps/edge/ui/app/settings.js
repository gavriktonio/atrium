// @ts-check
// Settings: how projects are shown (alias, icon, colour, group, archive),
// appearance, Tasks and Today, calendars, capture and keys (the app's own
// edge.yaml: hotkeys, how much a capture reads, Accessibility, Start chat),
// and the connection with pairing. Project settings are kept on this
// device for now (ADR 0018); nothing here changes Notion.

import { html, useEffect, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { ago, isOpen, pl } from "./format.js";
import { SECTIONS } from "./today.js";
import { Head, ICON, PMark } from "./parts.js";

/**
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").AppInfo} AppInfo
 * @typedef {import("../types/views").CalendarInfo} CalendarInfo
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("../types/views").SettingsInfo} SettingsInfo
 * @typedef {import("../types/views").EdgeSettings} EdgeSettings
 * @typedef {import("../types/views").WorkMailInfo} WorkMailInfo
 * @typedef {import("../types/views").WorkMailSettings} WorkMailSettings
 * @typedef {import("../types/views").ChatModel} ChatModel
 * @typedef {import("../types/views").HandoffTarget} HandoffTarget
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {(patch: (s: EdgeSettings) => void, msg: string) => void} SaveSettings
 */

/** One line for the sidebar and the status bar. @param {Connection} c */
export function statusLine(c) {
  if (!c.configured) return { title: "Not connected", detail: "Pair this device with a hub", cls: "off" };
  if (c.reachable === false) {
    return { title: "Hub unreachable", detail: `Data from ${ago(c.synced_at)}${c.queued ? ` · ${c.queued} waiting` : ""}`, cls: "offline" };
  }
  if (c.reachable == null) return { title: "Connecting…", detail: c.hub_url ?? "", cls: "wait" };
  return { title: "Connected", detail: `Synced ${ago(c.synced_at)}${c.live ? " · live" : ""}`, cls: "" };
}

export const SNAV = /** @type {const} */ ([
  ["projects", "Projects"],
  ["general", "General"],
  ["tasks", "Tasks and Today"],
  ["calendars", "Calendars"],
  ["capture", "Capture and keys"],
  ["connection", "Connection"],
]);

/** A settings row: a label with words below, a control on the right. @param {{ label: unknown, desc?: unknown, children?: unknown }} p */
const Row = ({ label, desc, children }) =>
  html`<div class="srow"><div class="grow"><b>${label}</b>${desc && html`<span>${desc}</span>`}</div><div class="sctl">${children}</div></div>`;

/**
 * The meeting-note settings as saved, with the defaults filled in.
 * @param {any} d
 * @returns {{ enabled: boolean; db: string; attendees: boolean }}
 */
function meetingNotes(d) {
  const m = d.meeting_notes ?? {};
  return { enabled: m.enabled ?? true, db: m.db ?? OPENWHISPR_DB, attendees: m.attendees ?? true };
}

/** Where OpenWhispr keeps its notes on a Mac (`meeting_notes.db`'s default). */
const OPENWHISPR_DB = "~/Library/Application Support/open-whispr/transcriptions.db";

/** @param {{ on: boolean, label: string, set: (v: boolean) => void }} p */
const Switch = ({ on, label, set }) =>
  html`<button class=${`sw${on ? " on" : ""}`} role="switch" aria-checked=${on} aria-label=${label} onClick=${() => set(!on)}><i></i></button>`;

/** @param {{ value: string, opts: [string, string][], set: (v: string) => void }} p */
const Seg = ({ value, opts, set }) =>
  html`<div class="seg">${opts.map(([v, l]) => html`<button key=${v} class=${value === v ? "on" : ""} aria-pressed=${value === v} onClick=${() => set(v)}>${l}</button>`)}</div>`;

/** A choice as a pill that opens a menu. @param {{ ctx: Ctx, value: string, opts: [string, string][], set: (v: string) => void }} p */
const Choice = ({ ctx, value, opts, set }) =>
  html`<button class="pill" onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "choice", at: /** @type {HTMLElement} */ (e.currentTarget), options: opts, value, set })}>
    ${opts.find(([v]) => v === value)?.[1] ?? value}${ICON.down}</button>`;

/**
 * A text field that commits on blur or Enter, each with Undo.
 * @param {{ value: string, placeholder?: string, label: string, id: string, onCommit: (v: string) => void }} p
 */
function Commit({ value, placeholder, label, id, onCommit }) {
  const [v, setV] = useState(/** @type {string|null} */ (null));
  const cur = v ?? value;
  const done = () => {
    if (v !== null && v.trim() !== value) onCommit(v.trim());
    setV(null);
  };
  return html`<label class="pedit"><input id=${id} value=${cur} placeholder=${placeholder} spellcheck=${false} aria-label=${label} title=${label}
      onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)} onBlur=${done}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        if (e.key === "Enter") /** @type {HTMLElement} */ (e.currentTarget).blur();
        if (e.key === "Escape") {
          e.stopPropagation();
          setV(null);
          /** @type {HTMLElement} */ (e.currentTarget).blur();
        }
      }} />${ICON.pen}</label>`;
}

/** @param {{ ctx: Ctx }} p */
function ProjectsPane({ ctx }) {
  const { m, prefs } = ctx;
  const open = m.every.filter((t) => isOpen(t.status));
  /** @param {string} id */
  const n = (id) => open.filter((t) => t.project === id).length;
  /** @param {(p: Prefs) => void} fn @param {string} msg */
  const edit = (fn, msg) => {
    const next = structuredClone(prefs);
    fn(next);
    ctx.savePrefs(next, msg);
  };
  /** @param {import("./model.js").Project} P */
  const row = (P) => html`<div class="prw" key=${P.id} style=${`--c:var(--p${P.color})`}>
    <button class="picb" title="Icon and colour" aria-label=${`Icon and colour of ${P.name}`}
      onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "p-icon", at: /** @type {HTMLElement} */ (e.currentTarget), project: P.id })}><${PMark} m=${m} id=${P.id} /></button>
    <div class="pnm">
      <${Commit} id=${`alias-${P.id}`} value=${P.name} label="The name Atrium shows. Clear it to use the name from Notion."
        onCommit=${(/** @type {string} */ v) => {
          const alias = v && v !== P.full ? v : null;
          edit((p) => (p.projects[P.id] = { ...p.projects[P.id], alias }), alias ? `${P.full} now shows as ${alias}` : `${P.full} shows its Notion name again`);
        }} />
      <span>${P.alias ? `${P.full} in Notion · ` : ""}${n(P.id)} open</span>
    </div>
    <div class="pact">
      <button class=${`pill${P.group ? "" : " ghost"}`} onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "p-group", at: /** @type {HTMLElement} */ (e.currentTarget), project: P.id })}>
        ${P.group ? prefs.groups.find((g) => g.id === P.group)?.name : "No group"}${ICON.down}</button>
      <button class="mini" onClick=${() => ctx.archive(P.id, true, `Archived ${P.name}. ${n(P.id) ? `Its ${n(P.id)} open ${pl(n(P.id), "task")} are hidden on every device.` : "It is hidden on every device."}`)}>Archive</button>
    </div>
  </div>`;
  const archived = m.projects.filter((p) => p.archived);
  return html`<h2 class="sh">Projects</h2>
    <p class="sp">How Atrium shows your Notion projects: a shorter name, an icon and colour, a group, or hidden. Nothing here changes Notion.
      ${prefs.kept === "hub" ? " The choices are kept on the hub, so every device shows the same." : " Archiving is kept on the hub, so every device hides the same projects; names, icons, colours and groups are kept on this device for now."}</p>
    ${m.tree.map((a) => html`<div class="sacct" key=${a.account}>
      <div class="gh caps">${a.account}<span class="rule"></span>
        <button class="lnk" onClick=${() => {
          const id = `g${Date.now().toString(36)}`;
          edit((p) => p.groups.push({ id, name: "New group", account: a.account }), "Group added");
          setTimeout(() => /** @type {HTMLInputElement|null} */ (document.getElementById(`grp-${id}`))?.select(), 50);
        }}>New group</button></div>
      ${a.groups.map((g) => html`<div class="sgrp" key=${g.id}>
        <div class="sgh">${ICON.projects}
          <${Commit} id=${`grp-${g.id}`} value=${g.name} label="Rename the group"
            onCommit=${(/** @type {string} */ v) => v && edit((p) => { const x = p.groups.find((y) => y.id === g.id); if (x) x.name = v; }, `Group renamed to ${v}`)} />
          <span class="hint">${g.projects.length} ${pl(g.projects.length, "project")}</span>
          <button class="mini" onClick=${() => edit((p) => { p.groups = p.groups.filter((y) => y.id !== g.id); }, `Removed the group ${g.name}. Its projects stay.`)}>Remove group</button>
        </div>
        ${g.projects.length ? g.projects.map(row) : html`<p class="none" style="padding:8px 13px;margin:0">Empty. Put a project in it from the project's group menu.</p>`}
      </div>`)}
      ${a.projects.length > 0 && html`<div class="sgrp">${a.projects.map(row)}</div>`}
    </div>`)}
    <div class="sacct">
      <div class="gh caps">Archived <span class="n">${archived.length}</span><span class="rule"></span></div>
      <p class="sp">An archived project and its tasks are hidden on every device and from agents: lists, the project filter, the calendar, search and Review. It stays as it is in Notion.</p>
      ${archived.length
        ? html`<div class="sgrp">${archived.map((P) => html`<div class="prw arch" key=${P.id}><${PMark} m=${m} id=${P.id} />
            <div class="pnm"><b>${P.name}</b><span>${P.account}</span></div>
            <div class="pact"><button class="mini" onClick=${() => ctx.archive(P.id, false, `Restored ${P.name}`)}>Restore</button></div></div>`)}</div>`
        : html`<p class="none">Nothing is archived.</p>`}
    </div>`;
}

/**
 * @param {{ ctx: Ctx, tab: string, setTab: (t: string) => void, conn: Connection, info: AppInfo|null, calendars: CalendarInfo[], onRefresh: () => void }} p
 */
export function Settings({ ctx, tab, setTab, conn, info, calendars, onRefresh }) {
  const ui = ctx.ui;
  // The app's own settings (edge.yaml), read when Settings opens.
  const [sinfo, setSinfo] = useState(/** @type {SettingsInfo|null} */ (null));
  const [serr, setSerr] = useState(/** @type {string|null} */ (null));
  useEffect(() => {
    api.settings().then(setSinfo, (e) => setSerr(message(e)));
  }, []);
  /** Saves at once, with Undo; a refused value says why and stays as it was. @type {SaveSettings} */
  const saveSettings = (patch, msg) => {
    if (!sinfo) return;
    const before = sinfo.settings;
    const next = structuredClone(before);
    patch(next);
    api.saveSettings(next).then(
      (i) => {
        setSinfo(i);
        ctx.act(msg, () => api.saveSettings(before).then(setSinfo, (e) => ctx.toast(`Not undone: ${message(e)}`, true)));
      },
      (e) => ctx.toast(`Not saved: ${message(e)}`, true),
    );
  };
  /** @param {string} k @param {boolean} [d] */
  const flag = (k, d = true) => (ui[k] === undefined ? d : !!ui[k]);
  /** @param {string} k @param {string} label @param {string} [desc] @param {boolean} [d] */
  const sw = (k, label, desc, d = true) => html`<${Row} label=${label} desc=${desc}><${Switch} on=${flag(k, d)} label=${label} set=${(/** @type {boolean} */ v) => ctx.setUi(k, v)} /><//>`;
  const panes = {
    projects: () => html`<${ProjectsPane} ctx=${ctx} />`,
    general: () => html`<h2 class="sh">Appearance</h2>
      <${Row} label="Theme" desc="System follows your Mac or phone."><${Seg} value=${ui.theme ?? "system"} opts=${[["system", "System"], ["light", "Light"], ["dark", "Dark"]]} set=${(/** @type {string} */ v) => ctx.setUi("theme", v)} /><//>
      <${Row} label="Rows" desc="Compact puts each task on one line."><${Seg} value=${ui.rows ?? "roomy"} opts=${[["roomy", "Roomy"], ["compact", "Compact"]]} set=${(/** @type {string} */ v) => ctx.setUi("rows", v)} /><//>
      <${Row} label="Opens on"><${Choice} ctx=${ctx} value=${ui.opens ?? "today"} opts=${[["today", "Today"], ["inbox", "Inbox"], ["tasks", "Tasks"], ["calendar", "Calendar"]]} set=${(/** @type {string} */ v) => ctx.setUi("opens", v)} /><//>
      <${Row} label="Week starts on"><${Choice} ctx=${ctx} value=${ui.weekStart ?? "Monday"} opts=${[["Monday", "Monday"], ["Sunday", "Sunday"], ["Saturday", "Saturday"]]} set=${(/** @type {string} */ v) => ctx.setUi("weekStart", v)} /><//>
      <p class="sp" style="margin-top:22px">Open at login is in the menu bar menu on the Mac. The capture hotkey and Start chat are under Capture and keys.</p>`,
    tasks: () => html`<h2 class="sh">Tasks</h2>
      ${sw("mineRule", "Unassigned personal tasks are mine", "Databases without a people field (personal ones, usually): with this on, their tasks show under Mine.")}
      <${Row} label="New tasks go to" desc="When nothing else says which project: the project filter, the page you are on, or this.">
        <${Choice} ctx=${ctx} value=${ui.newTo ?? ""} opts=${[["", "The first project"], ...ctx.m.live.filter((p) => p.writable).map((p) => /** @type {[string, string]} */ ([p.id, p.name]))]} set=${(/** @type {string} */ v) => ctx.setUi("newTo", v)} /><//>
      <h2 class="sh" style="margin-top:30px">Today</h2><p class="sp">The sections the Today screen shows.</p>
      ${SECTIONS.map(([k, l, d]) => html`<div key=${k}>${sw(k, l, d)}</div>`)}
      <${Row} label="Rows in a section before “Show more”"><${Choice} ctx=${ctx} value=${String(ui.sectionRows ?? "5")} opts=${[["3", "3"], ["5", "5"], ["8", "8"], ["All", "All"]]} set=${(/** @type {string} */ v) => ctx.setUi("sectionRows", v)} /><//>`,
    calendars: () => {
      const off = /** @type {string[]} */ (ui.calOff ?? []);
      const writable = calendars.filter((c) => c.writable);
      return html`<h2 class="sh">Calendars</h2><p class="sp">Entries come from these calendars. Switching one off hides it on this device; the hub keeps syncing it and copies Notion calendars to Google.</p>
        ${calendars.length
          ? calendars.map((c) => html`<div key=${c.ref}><${Row} label=${html`<span class="sq" style=${`--c:${c.project ? `var(--p${ctx.m.project(c.project).color})` : "var(--pcal)"}`}></span>${c.name}`}
              desc=${`${c.connector === "google" ? "Google" : "Notion"} · ${c.account}${c.project ? ` · linked to ${ctx.m.project(c.project).name}` : ""} · ${c.writable ? "you can add entries" : "read-only"}${c.last_error ? ` · last error: ${c.last_error}` : ""}`}>
              <${Switch} on=${!off.includes(c.ref)} label=${c.name} set=${(/** @type {boolean} */ v) => ctx.setUi("calOff", v ? off.filter((x) => x !== c.ref) : [...off, c.ref])} /><//></div>`)
          : html`<p class="none">No calendars for this device. Its token may lack <code>meetings:read</code>.</p>`}
        ${writable.length > 0 && html`<${Row} label="New entries go to"><${Choice} ctx=${ctx} value=${ui.calNew ?? writable[0].ref} opts=${writable.map((c) => /** @type {[string, string]} */ ([c.ref, c.name]))} set=${(/** @type {string} */ v) => ctx.setUi("calNew", v)} /><//>`}
        <h2 class="sh" style="margin-top:30px">Week and month</h2>
        ${sw("calTasks", "Show my due tasks in the grids", "In the week's all-day row and in the month's days.")}
        ${sw("longBack", "Draw long personal entries as background", "A Google entry of six hours or more, such as a work-location block, sits behind the others.")}`;
    },
    capture: () => html`${sinfo?.capture !== false && html`<${CapturePane} ctx=${ctx} info=${sinfo} error=${serr} save=${saveSettings} />`}
      <h2 class="sh" style="margin-top:30px">In the app</h2>
      <div class="skeys">${[
        ["⌘K", "Search, jump, run a command"], ["N", "New task"], ["F", "Show only some projects"], ["J / K", "Next and previous row"],
        ["Click the box", "Start, then done (Shift-click steps back)"], ["X", "Mark done"], ["S", "Start, or change the status"], ["D", "Date"], ["T", "Due today"], ["P", "Priority"], ["A", "Assign"],
        ["M", "Move to another project (or drag it onto one)"], ["B", "A task it waits for"], ["H", "Hand off to an agent in T3 (on the desktop)"], ["⌘⌫", "Delete the task (to Notion's trash)"],
        ["⌘[", "Back to the task you came from, in the pane"],
        ["1 – 5", "Today, Inbox, Tasks, Calendar, Review"], ["⌘Z", "Undo the last action, and the one before"], ["/", "Filter the list by title"],
        ["Right-click", "A row's menu, with these keys"], ["↵ and E", "In the Inbox: create the task, dismiss"], ["⌘R", "Refresh"], ["Esc", "Close"],
      ].map(([k, l]) => html`<div key=${k}><kbd>${k}</kbd><span>${l}</span></div>`)}</div>`,
    connection: () => html`<${ConnectionPane} conn=${conn} info=${info} onRefresh=${onRefresh} settings=${sinfo} save=${saveSettings} />`,
  };
  const cur = /** @type {keyof typeof panes} */ (tab === "keys" ? "capture" : tab in panes ? tab : "projects");
  return html`<${Head} title="Settings" lede="How Atrium looks and behaves, and how it shows your projects." />
    <div class="vbody" data-sc=${`settings:${cur}`}><div class="setwrap">
      <nav class="snav">${SNAV.map(([v, l]) => html`<button key=${v} class=${cur === v ? "on" : ""} aria-current=${cur === v} onClick=${() => setTab(v)}>${l}</button>`)}</nav>
      <div class="spane">${panes[cur]()}</div>
    </div></div>`;
}

/**
 * Connection: which hub, whether it answers, what waits, and pairing.
 * @param {{ conn: Connection, info: AppInfo|null, onRefresh: () => void, settings: SettingsInfo|null, save: SaveSettings }} p
 */
function ConnectionPane({ conn, info, onRefresh, settings, save }) {
  const [link, setLink] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const s = statusLine(conn);
  /** @param {Event} e */
  const pair = async (e) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.pair(link.trim());
      setLink("");
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  };
  return html`<h2 class="sh">Connection</h2>
    <div class=${`cstat ${s.cls}`}><span class=${`sdot ${s.cls}`}></span><b>${s.title}</b><span>${s.detail}</span></div>
    <${Row} label="Hub address" desc="Where the hub answers, e.g. http://hermes-live:7410. The token stays as it is; a new hub needs pairing.">
      ${settings
        ? html`<${Commit} id="hub-url" value=${settings.settings.hub_url ?? conn.hub_url ?? ""} placeholder="http://hermes-live:7410" label="The hub's address"
            onCommit=${(/** @type {string} */ v) => save((s) => (s.hub_url = v || null), v ? `The hub is now ${v}` : "Hub address removed")} />`
        : html`<code>${conn.hub_url ?? "none"}</code>`}<//>
    <${Row} label="Last sync">${ago(conn.synced_at)}<//>
    <${Row} label="Live updates" desc=${conn.live ? "" : "Off: refreshing when you open a screen and every minute."}>${conn.live ? "On" : "Off"}<//>
    <${Row} label="Waiting to send" desc="Changes made offline are kept on this device and sent when the hub is back.">${conn.queued ? `${conn.queued} ${pl(conn.queued, "change")}` : "Nothing"}<//>
    ${conn.error && html`<${Row} label="Last error"><span class="bad">${conn.error}</span><//>`}
    <${Row} label="Refresh everything" desc="Reads every screen from the hub again."><button class="btn" onClick=${onRefresh} disabled=${!conn.configured}>Refresh</button><//>
    <h2 class="sh" style="margin-top:30px">${conn.configured ? "Pair with another hub" : "Pair this device"}</h2>
    <p class="sp">On the hub, run <code>atrium-hub token create ${info?.os ?? "phone"} --qr</code> with the scopes from the Atrium app guide, then scan the QR code with the phone or paste the <code>atrium://pair?…</code> link here. The device needs Tailscale to reach the hub.</p>
    <form class="append" style="max-width:520px" onSubmit=${pair}>
      <input id="pair-link" placeholder="atrium://pair?hub=…&token=…" value=${link} onInput=${(/** @type {any} */ e) => setLink(e.currentTarget.value)} required />
      <button class="btn primary" type="submit" disabled=${busy || !link.trim()}>${busy ? "Connecting…" : "Connect"}</button>
    </form>
    ${error && html`<p class="err" role="alert">${error}</p>`}
    <p class="sp" style="margin-top:22px">Atrium ${info?.version ?? ""} on ${info?.os ?? ""}${info?.hotkey ? ` · capture with ${info.hotkey}` : ""}</p>`;
}

/** A key press in Tauri's hotkey syntax (`Ctrl+Alt+T`), once it has a key and a modifier. @param {KeyboardEvent} e */
export function accel(e) {
  const code = e.code;
  if (!code || /^(Shift|Control|Alt|Meta|OS|Fn)(Left|Right)?$/.test(code)) return null;
  const mods = [e.metaKey && "Cmd", e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift"].filter(Boolean);
  if (!mods.length) return null;
  const key = /^Key([A-Z])$/.exec(code)?.[1] ?? /^Digit(\d)$/.exec(code)?.[1] ?? code;
  return [...mods, key].join("+");
}

/** A hotkey: click, then press the new keys (Esc stops). @param {{ value: string, label: string, onCommit: (v: string) => void }} p */
function HotkeyField({ value, label, onCommit }) {
  const [rec, setRec] = useState(false);
  const [hint, setHint] = useState("");
  return html`<button class=${`pill hk${rec ? " rec" : ""}`} aria-label=${label} title=${rec ? "Press the keys, with Ctrl, Alt, Shift or ⌘; Esc stops" : "Click, then press the new keys"}
      onClick=${() => { setRec(!rec); setHint(""); }} onBlur=${() => setRec(false)}
      onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
        if (!rec) return;
        e.preventDefault();
        e.stopPropagation();
        if (e.key === "Escape") return setRec(false);
        const k = accel(e);
        if (!k) return setHint("Add Ctrl, Alt, Shift or ⌘");
        setRec(false);
        if (k !== value) onCommit(k);
      }}>${rec ? hint || "Press the keys…" : value}</button>`;
}

/** A whole number that commits on blur or Enter. @param {{ value: number, min: number, label: string, onCommit: (v: number) => void }} p */
function NumberField({ value, min, label, onCommit }) {
  const [v, setV] = useState(/** @type {string|null} */ (null));
  const done = () => {
    const n = Number(v);
    if (v !== null && Number.isInteger(n) && n >= min && n !== value) onCommit(n);
    setV(null);
  };
  return html`<input class="sinput num" type="number" min=${min} step="1" aria-label=${label} value=${v ?? String(value)}
    onInput=${(/** @type {any} */ e) => setV(e.currentTarget.value)} onBlur=${done}
    onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && /** @type {HTMLElement} */ (e.currentTarget).blur()} />`;
}

/** Whether Atrium may read other apps' text; asks again when the window comes back. @param {{ initial: boolean }} p */
function Accessibility({ initial }) {
  const [on, setOn] = useState(initial);
  useEffect(() => {
    const check = () => api.accessibility(false).then((v) => v !== null && setOn(v), () => {});
    addEventListener("focus", check);
    return () => removeEventListener("focus", check);
  }, []);
  return html`<${Row} label="Accessibility permission" desc="Lets the hotkey read the selection, the text around it, the window and the page's address in other apps. Without it, Atrium copies the selection with ⌘C and gets less context.">
    <span class=${`access ${on ? "ok" : "no"}`}>${on ? html`${ICON.check}Allowed` : "Not allowed"}</span>
    ${!on && html`<button class="btn" onClick=${() => api.accessibility(true).then((v) => v !== null && setOn(v))}>Allow in System Settings…</button>`}
  <//>`;
}

/**
 * Capture and Start chat: edge.yaml, edited here and applied at once.
 * @param {{ ctx: Ctx, info: SettingsInfo|null, error: string|null, save: SaveSettings }} p
 */
function CapturePane({ ctx, info, error, save }) {
  const [models, setModels] = useState(/** @type {ChatModel[]|null} */ (null));
  if (!info) return html`<h2 class="sh">Capture</h2><p class=${error ? "err" : "none"}>${error ? `The settings could not be read: ${error}` : "Reading the settings…"}</p>`;
  const s = info.settings;
  const rows = models ?? s.chat.models;
  /** @param {number} i @param {keyof ChatModel} k @param {string} v */
  const setModel = (i, k, v) => setModels(rows.map((x, n) => (n === i ? { ...x, [k]: k === "lite_provider" ? v.trim() || null : v } : x)));
  const saveModels = () => {
    const next = rows.map((x) => ({ ...x, label: x.label.trim(), provider: x.provider.trim(), model: x.model.trim() }));
    save((d) => {
      d.chat.models = next;
      if (!next.some((x) => x.label === d.chat.default_model)) d.chat.default_model = next[0]?.label ?? "";
    }, "Chat models saved");
    setModels(null);
  };
  return html`<h2 class="sh">Capture</h2>
    <p class="sp">Select text in any app and press the hotkey: the task form opens with the hub's guesses. Changes here apply at once.</p>
    <${Row} label="Capture the selection as a task" desc="A global hotkey, so it works in every app. Choose one no other app uses.">
      <${HotkeyField} value=${s.hotkey} label="Capture hotkey" onCommit=${(/** @type {string} */ v) => save((d) => (d.hotkey = v), `Capture hotkey: ${v}`)} /><//>
    <${Row} label="Text around the selection" desc="Characters read on each side, which help the hub guess the project and the date.">
      <${NumberField} value=${s.context_chars} min=${0} label="Characters on each side" onCommit=${(/** @type {number} */ v) => save((d) => (d.context_chars = v), `Reads ${v} characters around a selection`)} /><//>
    <${Row} label="Longest selection" desc="Longer selections are cut to this many characters.">
      <${NumberField} value=${s.selection_chars} min=${1} label="Longest selection" onCommit=${(/** @type {number} */ v) => save((d) => (d.selection_chars = v), `Selections up to ${v} characters`)} /><//>
    ${info.accessibility != null && html`<${Accessibility} initial=${info.accessibility} />`}
    <h2 class="sh" style="margin-top:30px">Start chat</h2>
    <p class="sp">A second hotkey starts a T3 chat about the selection, with one of these models.</p>
    <${Row} label="Start a chat with the selection"><${HotkeyField} value=${s.chat.hotkey} label="Chat hotkey" onCommit=${(/** @type {string} */ v) => save((d) => (d.chat.hotkey = v), `Chat hotkey: ${v}`)} /><//>
    <${Row} label="Model the popup starts with">
      <${Choice} ctx=${ctx} value=${s.chat.default_model} opts=${s.chat.models.map((x) => /** @type {[string, string]} */ ([x.label, x.label]))} set=${(/** @type {string} */ v) => save((d) => (d.chat.default_model = v), `Chats start with ${v}`)} /><//>
    <${Row} label="T3 command" desc="The t3 program; ~/ is your home folder.">
      <${Commit} id="t3-command" value=${s.chat.t3.command} label="The t3 command" onCommit=${(/** @type {string} */ v) => v && save((d) => (d.chat.t3.command = v), "T3 command changed")} /><//>
    <${Row} label="T3 project" desc="The folder of the T3 project new chats start in.">
      <${Commit} id="t3-project" value=${s.chat.t3.project} label="The T3 project folder" onCommit=${(/** @type {string} */ v) => v && save((d) => (d.chat.t3.project = v), "T3 project changed")} /><//>
    <div class="srow" style="display:block">
      <b>Models</b><span class="faint small">Each is a T3 provider instance and a model slug. A lite provider runs the same model without T3's tools, and adds a switch to the popup.</span>
      <div class="models">
        <span class="caps mh">Name</span><span class="caps mh">Provider</span><span class="caps mh">Model</span><span class="caps mh">Lite provider</span><span class="mh"></span>
        ${rows.map((x, i) => html`
          <input key=${`l${i}`} class="sinput" value=${x.label} aria-label="Name" placeholder="Name" onInput=${(/** @type {any} */ e) => setModel(i, "label", e.currentTarget.value)} />
          <input key=${`p${i}`} class="sinput" value=${x.provider} aria-label="Provider" placeholder="claudeAgent" onInput=${(/** @type {any} */ e) => setModel(i, "provider", e.currentTarget.value)} />
          <input key=${`m${i}`} class="sinput" value=${x.model} aria-label="Model" placeholder="model slug" onInput=${(/** @type {any} */ e) => setModel(i, "model", e.currentTarget.value)} />
          <input key=${`x${i}`} class="sinput" value=${x.lite_provider ?? ""} aria-label="Lite provider" placeholder="none" onInput=${(/** @type {any} */ e) => setModel(i, "lite_provider", e.currentTarget.value)} />
          <button key=${`r${i}`} class="mini" disabled=${rows.length < 2} onClick=${() => setModels(rows.filter((_, n) => n !== i))} aria-label=${`Remove ${x.label}`}>Remove</button>`)}
      </div>
      <div class="actions" style="margin-top:8px">
        <button class="btn quiet" onClick=${() => setModels([...rows, { label: "", provider: "claudeAgent", model: "" }])}>Add a model</button>
        ${models && html`<button class="btn primary" onClick=${saveModels}>Save the models</button><button class="btn quiet" onClick=${() => setModels(null)}>Cancel</button>`}
      </div>
    </div>
    <${HandoffTargets} ctx=${ctx} s=${s} save=${save} />
    <h2 class="sh" style="margin-top:30px">Meeting notes</h2>
    <p class="sp">Finished OpenWhispr notes on this computer come into the Inbox, read-only: correct the summary in OpenWhispr, then push it to Notion or have an agent process it.</p>
    <${Row} label="Bring OpenWhispr notes into the Inbox">
      <${Switch} on=${s.meeting_notes?.enabled !== false} label="OpenWhispr notes" set=${(/** @type {boolean} */ v) =>
        save((d) => (d.meeting_notes = { ...meetingNotes(d), enabled: v }), v ? "OpenWhispr notes come into the Inbox" : "OpenWhispr notes stay out of the Inbox")} /><//>
    <${Row} label="Give notes their meeting's attendees" desc="A note you record during a Notion meeting gets its attendees as participants, by first name, so OpenWhispr can tell the speakers apart and name them.">
      <${Switch} on=${s.meeting_notes?.attendees !== false} label="Meeting attendees" set=${(/** @type {boolean} */ v) =>
        save((d) => (d.meeting_notes = { ...meetingNotes(d), attendees: v }), v ? "Notes get their meeting's attendees" : "Notes keep only OpenWhispr's participants")} /><//>
    <${Row} label="OpenWhispr's database" desc="Where OpenWhispr keeps its notes; ~/ is your home folder.">
      <${Commit} id="openwhispr-db" value=${s.meeting_notes?.db ?? OPENWHISPR_DB} label="OpenWhispr's database" onCommit=${(/** @type {string} */ v) =>
        v && save((d) => (d.meeting_notes = { ...meetingNotes(d), db: v }), "OpenWhispr database changed")} /><//>
    ${info.capture && html`<${WorkMail} ctx=${ctx} s=${s} save=${save} />`}
    <p class="sp sfile" style="margin-top:14px">Kept in <code>${info.file}</code>.</p>`;
}

/** What the work-mail watcher is doing, in words. @param {WorkMailInfo["status"]} st */
function workMailState(st) {
  switch (st.state) {
    case "ok": return `Watching · ${pl(st.items, "item")} and ${st.skipped} skipped since the app started${st.checked_at ? ` · checked ${ago(st.checked_at)}` : ""}`;
    case "choose_account": return "Choose the account to watch.";
    case "needs_access": return "Atrium needs Full Disk Access to read Apple Mail.";
    case "no_hub": return "Pair this app with the hub first.";
    case "waiting_for_mac": return "Waiting for Ollama on this Mac; new mail is read once it answers.";
    case "hub_unreachable": return "The hub can't be reached; trying again every minute.";
    case "error": return st.message ?? "Something went wrong; trying again every minute.";
    default: return "Off.";
  }
}

/**
 * Work mail from Apple Mail into the Inbox, classified on this Mac; the
 * bodies stay here (ADR 0033).
 * @param {{ ctx: Ctx, s: EdgeSettings, save: SaveSettings }} p
 */
function WorkMail({ ctx, s, save }) {
  const [info, setInfo] = useState(/** @type {WorkMailInfo|null} */ (null));
  useEffect(() => {
    const load = () => api.workMail().then(setInfo, () => {});
    load();
    const t = setInterval(load, 15000);
    addEventListener("focus", load);
    return () => { clearInterval(t); removeEventListener("focus", load); };
  }, []);
  const w = /** @type {WorkMailSettings} */ ({ enabled: false, mailbox: "work", ollama_url: "http://127.0.0.1:11434", backfill_days: 3, endpoint: "127.0.0.1:7412", ...s.work_mail });
  /** @param {Partial<WorkMailSettings>} patch @param {string} msg */
  const put = (patch, msg) => save((d) => (d.work_mail = { ...w, ...d.work_mail, ...patch }), msg);
  const accounts = info?.accounts ?? [];
  /** @param {import("../types/views").MailAccount} a */
  const name = (a) => [a.name ?? a.kind.toUpperCase(), a.address].filter(Boolean).join(" · ") + ` (${pl(a.inbox, "message")})`;
  return html`<h2 class="sh" style="margin-top:30px">Work mail</h2>
    <p class="sp">Mail of one Apple Mail account on this Mac becomes inbox items, one per thing an email asks; the rest goes to the Skipped log. It is classified here, on this Mac's Ollama: the hub only gets each item's title, sender, date and a one-line reason, never the email.</p>
    <${Row} label="Bring work mail into the Inbox" desc=${info ? workMailState(info.status) : null}>
      <${Switch} on=${w.enabled} label="Work mail" set=${(/** @type {boolean} */ v) => put({ enabled: v }, v ? "Work mail comes into the Inbox" : "Work mail stays out of the Inbox")} /><//>
    <${Row} label="Full Disk Access" desc="macOS lets Atrium read Apple Mail's messages only with Full Disk Access. Atrium only reads them, and never changes Mail's files.">
      <span class=${`access ${info?.access ? "ok" : "no"}`}>${info?.access ? html`${ICON.check}Allowed` : "Not allowed"}</span>
      ${info && !info.access && html`<button class="btn" onClick=${() => api.fullDiskAccess().catch((e) => ctx.toast(message(e), true))}>Allow in System Settings…</button>`}<//>
    <${Row} label="Account" desc="The Apple Mail account to watch. Mail that arrived while the Mac was off is read at the next start.">
      ${accounts.length
        ? html`<${Choice} ctx=${ctx} value=${w.account ?? ""} opts=${[["", "Choose…"], ...accounts.map((a) => /** @type {[string, string]} */ ([a.id, name(a)]))]}
            set=${(/** @type {string} */ v) => put({ account: v || null }, v ? "Watching that account" : "No account watched")} />`
        : html`<span class="faint small">${info?.access ? "No Mail accounts found" : "Allow Full Disk Access to list them"}</span>`}<//>
    ${info?.status.endpoint && html`<${Row} label="For other tools" desc="The same classifier answers on this Mac, without a token, like Ollama.">
      <code class="small">${info.status.endpoint}</code><//>`}`;
}

/**
 * Hand off to T3: which repository each project's tasks run in, kept on the
 * hub, and the machines that have it (ADR 0025).
 * @param {{ ctx: Ctx, s: EdgeSettings, save: SaveSettings }} p
 */
function HandoffTargets({ ctx, s }) {
  const { m } = ctx;
  const [info, setInfo] = useState(/** @type {import("../types/views").HandoffMachines|null} */ (null));
  const [edit, setEdit] = useState(/** @type {{ project: string, repo: string, base: string }[]|null} */ (null));
  const [busy, setBusy] = useState(false);
  const load = () => api.handoffMachines(null).then(setInfo, (e) => ctx.toast(message(e), true));
  useEffect(() => { load(); }, []);
  const saved = Object.entries(info?.repos ?? {}).map(([project, r]) => ({ project, repo: r.repo, base: r.base }));
  const rows = edit ?? saved;
  const known = [...new Set((info?.machines ?? []).flatMap((x) => x.places.map((p) => p.repo)))].sort();
  /** @param {number} i @param {"project"|"repo"|"base"} k @param {string} v */
  const set = (i, k, v) => setEdit(rows.map((x, n) => (n === i ? { ...x, [k]: v } : x)));
  const used = new Set(rows.map((x) => x.project));
  const free = m.live.filter((P) => !used.has(P.id));
  /** @param {string} repo */
  const where = (repo) => (info?.machines ?? []).filter((x) => x.places.some((p) => p.repo === repo)).map((x) => x.label).join(", ") || "no machine yet";
  const done = async () => {
    setBusy(true);
    try {
      const next = rows.map((x) => ({ ...x, repo: x.repo.trim().toLowerCase(), base: x.base.trim() || "main" })).filter((x) => x.project && x.repo);
      for (const x of next) {
        const old = saved.find((o) => o.project === x.project);
        if (!old || old.repo !== x.repo || old.base !== x.base) await api.setProjectRepo(x.project, x.repo, x.base);
      }
      for (const o of saved) if (!next.some((x) => x.project === o.project)) await api.setProjectRepo(o.project, "", null);
      ctx.toast("Repositories saved");
      setEdit(null);
      await load();
    } catch (e) {
      ctx.toast(message(e), true);
    }
    setBusy(false);
  };
  return html`<h2 class="sh" style="margin-top:30px">Hand off to T3</h2>
    <p class="sp">Hand off (<kbd>H</kbd> on a task) starts an agent on the task in T3, on this machine or another one with the Atrium app. A project with a repository here runs in it on whichever machine has it as a T3 project, in a new worktree on a branch named after the task. Other tasks run in T3's No project (<code>${s.handoff.no_project}</code>), without a worktree.</p>
    <div class="srow" style="display:block">
      <b>Project repositories</b><span class="faint small">Kept on the hub, for every device. Each machine offers the repositories under <code>${s.handoff.roots.join(", ")}</code> that are T3 projects (<code>t3 project add &lt;folder&gt;</code>).</span>
      ${rows.length > 0 && html`<div class="models targets">
        <span class="caps mh">Project</span><span class="caps mh">Repository</span><span class="caps mh">Base</span><span class="mh"></span>
        ${rows.map((x, i) => html`
          <select key=${`p${i}`} class="sinput" aria-label="Project" value=${x.project} onChange=${(/** @type {any} */ e) => set(i, "project", e.currentTarget.value)}>
            ${!m.live.some((P) => P.id === x.project) && html`<option value=${x.project}>${x.project || "Choose…"}</option>`}
            ${m.live.filter((P) => P.id === x.project || !used.has(P.id)).map((P) => html`<option key=${P.id} value=${P.id}>${P.name}</option>`)}
          </select>
          <span key=${`f${i}`}><input class="sinput" list="ho-repos" value=${x.repo} aria-label="Repository" placeholder="github.com/me/repo" onInput=${(/** @type {any} */ e) => set(i, "repo", e.currentTarget.value)} />
            <span class="faint small">${x.repo ? `On ${where(x.repo.trim().toLowerCase())}` : ""}</span></span>
          <input key=${`b${i}`} class="sinput" value=${x.base} aria-label="Base branch" placeholder="main" onInput=${(/** @type {any} */ e) => set(i, "base", e.currentTarget.value)} />
          <button key=${`r${i}`} class="mini" onClick=${() => setEdit(rows.filter((_, n) => n !== i))} aria-label=${`Remove ${m.project(x.project).name}`}>Remove</button>`)}
      </div>`}
      <datalist id="ho-repos">${known.map((r) => html`<option key=${r} value=${r} />`)}</datalist>
      <div class="actions" style="margin-top:8px">
        <button class="btn quiet" disabled=${!free.length || busy} onClick=${() => setEdit([...rows, { project: free[0]?.id ?? "", repo: "", base: "main" }])}>Add a project</button>
        ${edit && html`<button class="btn primary" disabled=${busy} onClick=${done}>Save the repositories</button><button class="btn quiet" disabled=${busy} onClick=${() => setEdit(null)}>Cancel</button>`}
      </div>
      ${info && html`<div class="faint small" style="margin-top:8px">Machines: ${info.machines.map((x) => `${x.label}${x.online ? "" : " (offline)"}`).join(", ") || "none yet"}</div>`}
    </div>`;
}
