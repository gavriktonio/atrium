// @ts-check
// The shell: the sidebar (screens, then accounts with their groups and
// projects, then the connection and Settings), the top bar (the project
// filter, search, New task), and the phone's tab bar with its round New button. On medium widths the
// sidebar is an icon rail.

import { html } from "../vendor/preact-htm.js";
import { isOpen } from "./format.js";
import { focusLabel, idsOf } from "./model.js";
import { dropOn, ICON, PMark } from "./parts.js";
import { statusLine } from "./settings.js";

/**
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").Screen} Screen
 * @typedef {import("../types/views").Connection} Connection
 */

/** The app's logo (app/icons/icon.svg), drawn inline so it needs no file. */
export const LOGO = html`<svg class="logo" viewBox="0 0 1024 1024" aria-hidden="true"><rect width="1024" height="1024" rx="228" fill="#124f4e"/><polygon points="272,182 752,182 636.8,354.4 387.2,354.4" fill="#053a3c"/><polygon points="272,182 387.2,354.4 335.2,697.6 172,842" fill="#1d6865"/><polygon points="752,182 852,842 688.8,697.6 636.8,354.4" fill="#1d6865"/><polygon points="172,842 335.2,697.6 688.8,697.6 852,842" fill="#08413f"/><polygon points="387.2,354.4 636.8,354.4 688.8,697.6 335.2,697.6" fill="#f4e8d6"/></svg>`;

/** @param {{ ctx: Ctx, project: string|null, inbox: number, conn: Connection }} p */
export function Sidebar({ ctx, project, inbox, conn }) {
  const { m } = ctx;
  const mine = m.shown.filter((t) => isOpen(t.status) && m.isMine(t));
  const nToday = mine.filter((t) => t.due && t.due <= m.today).length;
  const status = statusLine(conn);
  /** @param {Screen} v @param {string} label @param {number} [n] @param {boolean} [hot] */
  const nav = (v, label, n, hot) => html`<button class=${`nav${ctx.screen === v ? " on" : ""}`} aria-current=${ctx.screen === v ? "page" : undefined}
      onClick=${() => ctx.go(v)} title=${label}>${ICON[/** @type {keyof typeof ICON} */ (v)]}<span class="lbl">${label}</span>${n ? html`<span class=${`n${hot ? " hot" : ""}`}>${n}</span>` : null}</button>`;
  /** @param {string[]} ids */
  const inAll = (ids) => m.focus.size > 0 && ids.length > 0 && ids.every((i) => m.focus.has(i));
  /** The filter is exactly these. @param {string[]} ids */
  const isOnly = (ids) => inAll(ids) && ids.length === m.focus.size;
  /**
   * The funnel that shows on hover: show only this, on every screen. It
   * stays lit while it is the filter, and a second click shows all again.
   * @param {"account"|"group"|"project"} kind @param {string} id @param {string} name
   */
  const only = (kind, id, name) => {
    const on = isOnly(idsOf(m.tree, kind, id));
    return html`<button class=${`fonly${on ? " on" : ""}`} aria-pressed=${on} onClick=${(/** @type {Event} */ e) => { e.stopPropagation(); ctx.setFocus(kind, id, true); }}
      title=${on ? "Show all projects again" : `Show only ${name}, on every screen`} aria-label=${on ? "Show all projects again" : `Show only ${name}`}>${ICON.filter}</button>`;
  };
  /** A project: opens its page, and takes a task dragged onto it. @param {import("./model.js").Project} P @param {boolean} ind */
  const p = (P, ind) => {
    const d = dropOn(ctx, P.id);
    return html`<div key=${P.id} class=${`nav${ctx.screen === "project" && project === P.id ? " on" : ""}${m.inFocus(P.id) ? "" : " dim"}${d.cls}`}
      style=${ind ? "padding-left:24px" : undefined} role="link" tabindex="0" title=${d.why ?? (ctx.drag ? `Move to ${P.name}` : P.name)}
      onClick=${() => ctx.openProject(P.id)} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && ctx.openProject(P.id)} ...${d.on}>
    <${PMark} m=${m} id=${P.id} /><span class="lbl">${P.name}</span><span class="n">${m.openIn([P.id]) || ""}</span>${only("project", P.id, P.name)}
  </div>`;
  };
  return html`<aside class=${`side${ctx.drag ? " dragging" : ""}`}>
    <div class="brand">${LOGO}<span>Atrium</span></div>
    ${nav("today", "Today", nToday)}${nav("inbox", "Inbox", inbox, true)}${nav("tasks", "Tasks")}${nav("calendar", "Calendar")}${nav("review", "Review")}
    <div class="plist">
      ${m.tree.map((a) => {
        const ids = idsOf(m.tree, "account", a.account);
        if (!ids.length) return null;
        return html`<div key=${a.account} class="acct">
          <div class=${`slabel caps${inAll(ids) ? " on" : ""}`}>${a.account}${only("account", a.account, a.account)}</div>
          ${a.groups.filter((g) => g.projects.length).map((g) => {
            const sid = `sg:${g.id}`;
            const closed = ctx.collapsed.has(sid);
            const gids = g.projects.map((x) => x.id);
            return html`<div key=${g.id}>
              <div class=${`navg${inAll(gids) ? " on" : ""}`}>
                <button class="gname" onClick=${() => ctx.toggle(sid)} aria-expanded=${!closed}><span class=${`chev${closed ? "" : " open"}`}>${ICON.right}</span>${g.name}</button>
                <span class="n">${closed ? m.openIn(gids) : ""}</span>${only("group", g.id, g.name)}
              </div>
              ${!closed && g.projects.map((P) => p(P, true))}
            </div>`;
          })}
          ${a.projects.map((P) => p(P, false))}
        </div>`;
      })}
      ${!m.tree.length && html`<p class="pnone">Projects show up here once the hub has answered.</p>`}
    </div>
    <div class="sfoot" title=${conn.hub_url ? `${status.title}: ${conn.hub_url}` : status.title}>
      <span class=${`sdot ${status.cls}`}></span>
      <button class="lbl grow sconn" onClick=${() => ctx.go("settings")}>${status.cls ? status.title : status.detail}</button>
      <button class=${`ib${ctx.screen === "settings" ? " on" : ""}`} onClick=${() => ctx.go("settings")} title="Settings" aria-label="Settings">${ICON.settings}</button>
    </div>
  </aside>`;
}

/** The project filter, search and New task. @param {{ ctx: Ctx, onSearch: () => void }} p */
export function TopBar({ ctx, onSearch }) {
  const { m } = ctx;
  const narrow = ctx.tier === "narrow";
  const on = m.focus.size > 0;
  return html`<div class="top">
    ${ctx.screen !== "settings" &&
    html`<button class=${`focus${on ? " on" : ""}`} id="focus" title="Show only some projects, on every screen (F)"
        onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "focus", at: /** @type {HTMLElement} */ (e.currentTarget) })}>
        ${ICON.projects}<b>${focusLabel(m.tree, m.focus)}</b>${ICON.down}</button>
      ${on && html`<button class="ib" onClick=${() => ctx.setFocus("all")} title="Show all projects" aria-label="Show all projects">${ICON.x}</button>`}`}
    <span class="grow"></span>
    ${ctx.offline && html`<span class="offline-tag" title="Changes are kept on this device and sent when the hub is back">Offline</span>`}
    ${narrow
      ? html`<button class="ib" onClick=${onSearch} title="Search" aria-label="Search">${ICON.search}</button>`
      : html`<button class="find" onClick=${onSearch} title="Search (⌘K)">${ICON.search}<span>Search or jump to…</span><kbd>⌘K</kbd></button>
          <button class="btn primary" onClick=${() => ctx.newTask()}>${ICON.plus}New task <kbd>N</kbd></button>`}
  </div>`;
}

/** The phone's round button above the tab bar: a new task, or a new entry on Calendar. @param {{ ctx: Ctx }} p */
export function Fab({ ctx }) {
  const cal = ctx.screen === "calendar";
  return html`<button class="fab" onClick=${() => (cal ? ctx.newMeeting() : ctx.newTask())} aria-label=${cal ? "New calendar entry" : "New task"}>${ICON.plus}</button>`;
}

/** @param {{ ctx: Ctx, inbox: number }} p */
export function TabBar({ ctx, inbox }) {
  /** @param {Screen} v @param {string} label @param {number} [n] */
  const tab = (v, label, n) => {
    const on = ctx.screen === v || (v === "projects" && ["project", "review", "settings"].includes(ctx.screen));
    return html`<button class=${`tab${on ? " on" : ""}`} aria-current=${on ? "page" : undefined} onClick=${() => ctx.go(v)}>
      ${ICON[/** @type {keyof typeof ICON} */ (v)]}${label}${n ? html`<span class="n">${n}</span>` : null}</button>`;
  };
  return html`<nav class="tabbar">${tab("today", "Today")}${tab("inbox", "Inbox", inbox)}${tab("tasks", "Tasks")}${tab("calendar", "Calendar")}${tab("projects", "Projects")}</nav>`;
}
