// @ts-check
// Settings: how projects are shown (alias, icon, colour, group, archive),
// appearance, Tasks and Today, calendars, capture and keys, and the
// connection with pairing. Project settings are kept on this device for
// now (ADR 0018); nothing here changes Notion.

import { html, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { ago, isOpen, pl } from "./format.js";
import { SECTIONS } from "./today.js";
import { Head, ICON, PMark } from "./parts.js";

/**
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").AppInfo} AppInfo
 * @typedef {import("../types/views").CalendarInfo} CalendarInfo
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("./parts.js").Ctx} Ctx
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
  ["keys", "Capture and keys"],
  ["connection", "Connection"],
]);

/** A settings row: a label with words below, a control on the right. @param {{ label: unknown, desc?: unknown, children?: unknown }} p */
const Row = ({ label, desc, children }) =>
  html`<div class="srow"><div class="grow"><b>${label}</b>${desc && html`<span>${desc}</span>`}</div><div class="sctl">${children}</div></div>`;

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
      <button class="mini" onClick=${() => edit((p) => (p.projects[P.id] = { ...p.projects[P.id], archived: true }), `Archived ${P.name}. ${n(P.id) ? `Its ${n(P.id)} open ${pl(n(P.id), "task")} are hidden everywhere.` : "It is hidden everywhere."}`)}>Archive</button>
    </div>
  </div>`;
  const archived = m.projects.filter((p) => p.archived);
  return html`<h2 class="sh">Projects</h2>
    <p class="sp">How Atrium shows your Notion projects: a shorter name, an icon and colour, a group, or hidden. Nothing here changes Notion.
      ${prefs.kept === "hub" ? " The choices are kept on the hub, so every device shows the same." : " For now these choices are kept on this device; sharing them through the hub comes later."}</p>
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
      <p class="sp">An archived project and its tasks are hidden everywhere: lists, the project filter, the calendar, search and Review. It stays as it is in Notion.</p>
      ${archived.length
        ? html`<div class="sgrp">${archived.map((P) => html`<div class="prw arch" key=${P.id}><${PMark} m=${m} id=${P.id} />
            <div class="pnm"><b>${P.name}</b><span>${P.account} · ${n(P.id)} open</span></div>
            <div class="pact"><button class="mini" onClick=${() => edit((p) => (p.projects[P.id] = { ...p.projects[P.id], archived: false }), `Restored ${P.name}`)}>Restore</button></div></div>`)}</div>`
        : html`<p class="none">Nothing is archived.</p>`}
    </div>`;
}

/**
 * @param {{ ctx: Ctx, tab: string, setTab: (t: string) => void, conn: Connection, info: AppInfo|null, calendars: CalendarInfo[], onRefresh: () => void }} p
 */
export function Settings({ ctx, tab, setTab, conn, info, calendars, onRefresh }) {
  const ui = ctx.ui;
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
      <p class="sp" style="margin-top:22px">Open at login and the capture form live in the menu bar menu on the Mac.</p>`,
    tasks: () => html`<h2 class="sh">Tasks</h2>
      ${sw("mineRule", "Unassigned personal tasks are mine", "Databases without a people field (personal ones, usually): with this on, their tasks show under Mine.")}
      ${sw("keepDone", "Keep finished tasks until midnight", "A task you finish here stays in its list, struck through, for the rest of the day.")}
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
    keys: () => html`<h2 class="sh">Capture</h2>
      <${Row} label="Capture the selection as a task" desc="Works in any app. Opens the task form with the hub's guesses. Change it in edge.yaml (menu bar → Settings…).">
        ${info?.hotkey ? html`<kbd>${info.hotkey}</kbd>` : html`<span>Not on this device</span>`}<//>
      <h2 class="sh" style="margin-top:30px">In the app</h2>
      <div class="skeys">${[
        ["⌘K", "Search, jump, run a command"], ["N", "New task"], ["F", "Show only some projects"], ["J / K", "Next and previous row"],
        ["X", "Mark done"], ["S", "Start, or change the status"], ["D", "Date"], ["T", "Due today"], ["P", "Priority"], ["A", "Assign"],
        ["1 – 5", "Today, Inbox, Tasks, Calendar, Review"], ["⌘Z", "Undo the last action, and the one before"], ["/", "Filter the list by title"],
        ["Right-click", "A row's menu, with these keys"], ["↵ and E", "In the Inbox: create the task, dismiss"], ["⌘R", "Refresh"], ["Esc", "Close"],
      ].map(([k, l]) => html`<div key=${k}><kbd>${k}</kbd><span>${l}</span></div>`)}</div>`,
    connection: () => html`<${ConnectionPane} conn=${conn} info=${info} onRefresh=${onRefresh} />`,
  };
  const cur = /** @type {keyof typeof panes} */ (tab in panes ? tab : "projects");
  return html`<${Head} title="Settings" lede="How Atrium looks and behaves, and how it shows your projects." />
    <div class="vbody" data-sc=${`settings:${cur}`}><div class="setwrap">
      <nav class="snav">${SNAV.map(([v, l]) => html`<button key=${v} class=${cur === v ? "on" : ""} aria-current=${cur === v} onClick=${() => setTab(v)}>${l}</button>`)}</nav>
      <div class="spane">${panes[cur]()}</div>
    </div></div>`;
}

/** Connection: which hub, whether it answers, what waits, and pairing. @param {{ conn: Connection, info: AppInfo|null, onRefresh: () => void }} p */
function ConnectionPane({ conn, info, onRefresh }) {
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
    <${Row} label="Hub"><code>${conn.hub_url ?? "none"}</code><//>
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
