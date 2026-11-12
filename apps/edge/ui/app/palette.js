// @ts-check
// ⌘K: search tasks by title or key (TAS-12; everyone's, also outside the
// project filter), calendar entries and projects, jump to a screen, or run
// a command. With a task open, its own actions come first.

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { isOpen, shortDate, short, taskHit } from "./format.js";
import { SORT } from "./model.js";
import { ICON, PMark } from "./parts.js";
import { StatusIcon } from "./sizes.js";

/**
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {{ ic: unknown, l: string, hint: string, run: () => void }} Hit
 */

/**
 * @param {{ ctx: Ctx, meetings: MeetingItem[], onClose: () => void, theme: () => void, rowFor: (kind: string) => void }} p
 */
export function Palette({ ctx, meetings, onClose, theme, rowFor }) {
  const { m } = ctx;
  const [q, setQ] = useState("");
  const [i, setI] = useState(0);
  const ref = useRef(/** @type {HTMLInputElement|null} */ (null));
  useEffect(() => ref.current?.focus(), []);
  const needle = q.trim().toLowerCase();
  /** @param {string} s */
  const hit = (s) => !needle || s.toLowerCase().includes(needle);
  /** @type {Hit[]} */
  const out = [];
  const st = ctx.sel?.kind === "task" ? m.task(ctx.sel.ref) : undefined;
  if (st) {
    /** @type {[string, () => void][]} */
    const acts = [];
    if (st.writable) {
      acts.push(
        [isOpen(st.status) ? "Mark done" : "Reopen", () => ctx.finish(st)],
        ["Set a date…", () => rowFor("t-due")],
        ["Set the priority…", () => rowFor("t-pri")],
        ["Change the status…", () => rowFor("t-status")],
        ["Move to project…", () => rowFor("t-move")],
      );
      if (m.project(st.project).people.length) acts.push(["Assign…", () => rowFor("t-who")]);
      const handoff = ctx.handoff;
      if (handoff) acts.push(["Hand off to T3…", () => handoff(st)]);
    }
    // A recorded thread opens even when the account is read-only now.
    if (st.thread) {
      const link = st.thread.link;
      acts.push(["Open its T3 thread", () => ctx.open(link)]);
    }
    if (st.writable) acts.push(["Delete the task", () => ctx.remove(st)]);
    for (const [l, run] of acts) if (hit(l)) out.push({ ic: html`<${StatusIcon} t=${st} sm />`, l, hint: out.length ? "the same task" : short(st.title, 30), run });
  }
  for (const [v, l] of /** @type {[import("./parts.js").Screen, string][]} */ ([["today", "Today"], ["inbox", "Inbox"], ["tasks", "Tasks"], ["calendar", "Calendar"], ["review", "Review"], ["settings", "Settings"]])) {
    if (hit(l)) out.push({ ic: ICON[/** @type {keyof typeof ICON} */ (v === "settings" ? "settings" : v)], l, hint: "Go to", run: () => ctx.go(v) });
  }
  for (const P of m.live) {
    if (hit(P.name) || hit(P.full)) out.push({ ic: html`<${PMark} m=${m} id=${P.id} />`, l: P.name, hint: "Project", run: () => ctx.openProject(P.id) });
  }
  for (const a of m.tree) {
    const name = a.account[0].toUpperCase() + a.account.slice(1);
    if (hit(`Show only ${name}`)) out.push({ ic: ICON.projects, l: `Show only ${name}`, hint: "Project filter", run: () => ctx.setFocus("account", a.account, true) });
    for (const g of a.groups.filter((g) => g.projects.length)) {
      if (hit(`Show only ${g.name}`)) out.push({ ic: ICON.projects, l: `Show only ${g.name}`, hint: "Project filter", run: () => ctx.setFocus("group", g.id, true) });
    }
  }
  if (m.focus.size && hit("Show all projects")) out.push({ ic: ICON.projects, l: "Show all projects", hint: "Project filter", run: () => ctx.setFocus("all") });
  /** @type {[string, () => void][]} */
  const cmds = [
    ["New task", () => ctx.newTask()],
    ["New calendar entry", () => ctx.newMeeting()],
    [`Switch to ${document.documentElement.dataset.theme === "dark" || (!document.documentElement.dataset.theme && matchMedia("(prefers-color-scheme: dark)").matches) ? "light" : "dark"}`, theme],
    ["Show my blocked tasks", () => { ctx.setList("tasks", { s: new Set(["blocked"]), scope: "mine", who: new Set() }); ctx.go("tasks"); }],
    ["Show what the others have in progress", () => { ctx.setList("tasks", { s: new Set(["in_progress"]), scope: "others", who: new Set() }); ctx.go("tasks"); }],
  ];
  for (const [l, run] of cmds) if (hit(l)) out.push({ ic: ICON.right, l, hint: "Action", run });
  if (needle) {
    const tasks = m.every
      .filter((t) => taskHit(t, needle))
      .sort((a, b) => taskHit(b, needle) - taskHit(a, needle) || Number(!isOpen(a.status)) - Number(!isOpen(b.status)) || SORT.pri(a, b))
      .slice(0, 8);
    for (const t of tasks) {
      out.push({
        ic: html`<${StatusIcon} t=${t} sm />`, l: t.title,
        hint: (t.key ? `${t.key} · ` : "") + m.project(t.project).name + (m.inFocus(t.project, t.account) ? "" : " · outside the project filter"),
        run: () => {
          if (t.project && !m.inFocus(t.project, t.account)) ctx.setFocus("project", t.project);
          ctx.select({ kind: "task", ref: t.ref });
        },
      });
    }
    const seen = new Set();
    for (const x of meetings.filter((x) => x.title.toLowerCase().includes(needle) && !seen.has(x.title + x.start_date) && seen.add(x.title + x.start_date)).slice(0, 3)) {
      out.push({ ic: ICON.calendar, l: x.title, hint: shortDate(x.start_date), run: () => ctx.select({ kind: "meeting", ref: x.ref }) });
    }
  }
  const cur = Math.min(i, Math.max(0, out.length - 1));
  /** @param {Hit|undefined} h */
  const run = (h) => {
    if (!h) return;
    onClose();
    h.run();
  };
  // The phone: full screen from the top, so the keyboard does not cover the results.
  const narrow = ctx.tier === "narrow";
  return html`<div class="veil palv" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && onClose()}>
    <div class="pal" role="dialog" aria-label="Search">
      <div class="pq">${narrow ? html`<button class="ib" onClick=${onClose} aria-label="Close search">${ICON.back}</button>` : ICON.search}<input ref=${ref} id="pal-q" value=${q} autocomplete="off" enterkeyhint="search"
        placeholder=${narrow ? "Search tasks, entries, projects…" : "Search tasks (by title or ID), calendar entries and projects, or type a command"}
        onInput=${(/** @type {any} */ e) => { setQ(e.currentTarget.value); setI(0); }}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if (e.key === "ArrowDown") { e.preventDefault(); setI((cur + 1) % Math.max(1, out.length)); }
          else if (e.key === "ArrowUp") { e.preventDefault(); setI((cur - 1 + out.length) % Math.max(1, out.length)); }
          else if (e.key === "Enter") { e.preventDefault(); run(out[cur]); }
          else if (e.key === "Escape") { e.stopPropagation(); onClose(); }
        }} /></div>
      <div class="pl">
        ${out.length
          ? out.map((h, n) => html`<button key=${n} class=${`mi${n === cur ? " cur" : ""}`} onClick=${() => run(h)} onMouseMove=${() => n !== cur && setI(n)}>${h.ic}<span class="l">${h.l}</span><em>${h.hint}</em></button>`)
          : html`<p class="none" style="padding:10px">Nothing found.</p>`}
      </div>
      <div class="pf"><span>↑↓ move</span><span>↵ open</span><span>esc close</span></div>
    </div>
  </div>`;
}
