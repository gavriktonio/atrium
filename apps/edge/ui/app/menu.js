// @ts-check
// Menus: a popover next to what opened it, or a bottom sheet with a title
// and Cancel on the phone. One component draws every menu; `build` says
// what is in each (a task's row menu, its status, date, priority and
// people, size and parent task, the pane's + and other properties, the
// list's Filter and Display, the project filter, a project's icon and
// group, where a meeting note goes, and plain choices). A line can carry a
// row of cells before its name (a status in each size). The arrows walk a
// menu, and across a line's cells; Enter picks, Esc closes it and gives the
// focus back to what opened it.

import { html, useEffect, useLayoutEffect, useRef, useState } from "../vendor/preact-htm.js";
import { addDays, clock, dow, isOpen, parseDate, PRIORITY, propLabel, short, shortDate, snoozeTimes, STATUS } from "./format.js";
import { DUE, focusLabel, idsOf } from "./model.js";
import { Avatars, chainOf, flagOk, HELD, ICON, PMark, PriBars, PROJECT_ICONS, subtasksOf, TOUCH } from "./parts.js";
import { isParent, sizeName, SIZES, StatusIcon } from "./sizes.js";
import { addSubtasksTo } from "./subtasks.js";
import { addBlocker, clearBlockers, downstream } from "./blockers.js";

/**
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./parts.js").MenuReq} MenuReq
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").Priority} Priority
 * @typedef {import("../types/views").PropertyInfo} PropertyInfo
 * @typedef {import("../types/views").TaskSize} TaskSize
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {{ v: string, ic: unknown, on?: boolean, title: string, run: () => void }} Cell
 * @typedef {{ head: string } | { v: string, l: unknown, ic?: unknown, n?: unknown, on?: boolean|"mixed", run: () => void, only?: () => void, ind?: number, cls?: string, title?: string, off?: string|null, find?: string, cells?: Cell[] }} Item
 * @typedef {{ items: Item[], single?: boolean, cols?: boolean, note?: unknown, title?: string, date?: (d: string) => void, custom?: unknown, find?: string, more?: (q: string) => Item[] }} Built
 * @typedef {{ project: string|null, due: string|null, priority: Priority|null, assignees: string[] }} Draft
 */

/** @type {Priority[]} */
const PRIS = ["urgent", "high", "medium", "low"];

/** The task's database ref (`connector:account:database`). @param {TaskItem} t */
const dbOfRef = (t) => t.ref.split(":").slice(0, 3).join(":");

/** `t` and every task under it, as far as the views know them. @param {import("./model.js").Model} m @param {TaskItem} t */
function treeOf(m, t) {
  const out = new Set([t.ref]);
  /** @param {TaskItem} x @param {number} d */
  const walk = (x, d) => {
    for (const k of subtasksOf(m, x)) {
      if (out.has(k.ref) || d > 30) continue;
      out.add(k.ref);
      walk(k, d + 1);
    }
  };
  walk(t, 0);
  return out;
}

/** A task in a picker: its parents' titles, then its own. @param {import("./model.js").Model} m @param {TaskItem} t */
const pickLabel = (m, t) => [...chainOf(m, t).map((a) => short(a.title, 18)), t.title || "Untitled"].join(" › ");

/**
 * Open tasks in `t`'s database for a dependency picker: siblings under
 * `t`'s parent first, then its project's, then the rest, and the ones in
 * `loop` (which would close a loop) last.
 * @param {import("./model.js").Model} m @param {TaskItem} t @param {(x: TaskItem) => boolean} keep @param {Set<string>} loop
 */
function depCandidates(m, t, keep, loop) {
  const sib = (/** @type {TaskItem} */ x) => !!t.parent && x.parent?.ref === t.parent.ref;
  const near = (/** @type {TaskItem} */ x) => x.project === t.project;
  return m.every
    .filter((x) => dbOfRef(x) === dbOfRef(t) && isOpen(x.status) && x.ref !== t.ref && !x.ref.startsWith("new:") && keep(x))
    .sort((a, b) => Number(loop.has(a.ref)) - Number(loop.has(b.ref)) || Number(sib(b)) - Number(sib(a)) || Number(near(b)) - Number(near(a)) || a.title.localeCompare(b.title));
}

/** Shortcut dates, for a task's date menu. @param {string} today */
export function datePresets(today) {
  const fri = addDays(today, (5 - dow(today) + 7) % 7 || 7);
  const monday = addDays(today, (8 - dow(today)) % 7 || 7);
  return [
    [today, "Today"],
    [addDays(today, 1), "Tomorrow"],
    [fri, "This Friday"],
    [monday, "Next Monday"],
    [addDays(today, 14), "In two weeks"],
  ];
}

/**
 * What a menu holds.
 * @param {MenuReq} req @param {Ctx} ctx
 * @returns {Built}
 */
export function build(req, ctx) {
  const { m } = ctx;
  const t = req.ref ? m.task(req.ref) : undefined;
  const draft = /** @type {{ value: Draft, set: (c: Partial<Draft>) => void }|undefined} */ (req.draft);
  /** The thing a field menu edits: a task (written at once, with Undo) or a draft. */
  const o = draft ? draft.value : t ? { project: t.project ?? null, due: t.due ?? null, priority: t.priority ?? null, assignees: t.assignees ?? [] } : null;
  switch (req.kind) {
    case "ctx": {
      if (!t) return { items: [] };
      const open = isOpen(t.status);
      const ro = !t.writable;
      const flagged = m.flags.has(t.ref) && !ctx.relevant.has(t.ref) && open;
      /** @type {Item[]} */
      const items = [
        { v: "open", l: "Open", n: "↵", run: () => ctx.select({ kind: "task", ref: t.ref }) },
      ];
      if (!ro) {
        items.push({ v: "done", l: open ? "Mark done" : "Reopen", n: "X", run: () => ctx.finish(t) });
        if (open && t.status === "todo") items.push({ v: "start", l: "Start", n: "S", run: () => ctx.start(t) });
        if (flagged) items.push({ v: "ok", l: "Still relevant", run: () => ctx.act(`Still relevant: ${t.title.slice(0, 30)}`, flagOk(ctx, t.ref)) });
        items.push(
          { head: "Change" },
          { v: "t-status", l: "Status…", n: t.status === "todo" ? "" : "S", run: () => ctx.menu({ ...req, kind: "t-status" }) },
          { v: "t-due", l: "Date…", n: "D", run: () => ctx.menu({ ...req, kind: "t-due" }) },
          { v: "today", l: "Due today", n: "T", run: () => ctx.change(t, { due: m.today }, "Due today") },
          { v: "t-pri", l: "Priority…", n: "P", run: () => ctx.menu({ ...req, kind: "t-pri" }) },
        );
        if (m.project(t.project).people.length) items.push({ v: "t-who", l: "Assign…", n: "A", run: () => ctx.menu({ ...req, kind: "t-who" }) });
        items.push({ v: "t-move", l: "Move to project…", n: "M", run: () => ctx.menu({ ...req, kind: "t-move" }) });
        const db = m.dbOf(t);
        if (db?.size_field) items.push({ v: "t-size", l: "Size…", run: () => ctx.menu({ ...req, kind: "t-size" }) });
        if (db?.subtask_field && !t.ref.startsWith("new:")) {
          items.push({ head: "Subtasks" }, { v: "t-parent", l: "Make a subtask of…", run: () => ctx.menu({ ...req, kind: "t-parent" }) });
          if (!isParent(t)) items.push({ v: "split", l: "Add subtasks", run: () => addSubtasksTo(ctx, t) });
          if (t.parent) items.push({ v: "out", l: "Move out of its parent", run: () => ctx.change(t, { parent: null }, `Moved out of ${short(t.parent?.title ?? "its parent", 30)}`) });
        }
        if (db?.dependency_field && !t.ref.startsWith("new:")) {
          items.push(
            { head: "Dependencies" },
            { v: "t-blocker", l: "Blocked by…", run: () => ctx.menu({ ...req, kind: "t-blocker" }) },
            { v: "t-blocks", l: "Blocks…", run: () => ctx.menu({ ...req, kind: "t-blocks" }) },
          );
          if ((t.blocked_by ?? []).length) items.push({ v: "unblock", l: "Not blocked by anything", run: () => clearBlockers(ctx, t) });
        }
      }
      if (t.url) items.push({ v: "notion", l: "Open in Notion", run: () => t.url && ctx.open(t.url) });
      if (!ro) items.push({ v: "delete", l: "Delete", n: "⌘⌫", cls: "danger", run: () => ctx.remove(t) });
      return { items, single: true, title: t.title };
    }
    case "t-status": {
      if (!t) return { items: [] };
      const st = m.project(t.project).statuses;
      // With a size field, each status carries the task's icon in every size:
      // one click sets both, and the name keeps the size.
      const sized = !!m.dbOf(t)?.size_field;
      /** @param {string} name @param {TaskStatus} s @param {UpdateTaskRequest} set @param {boolean} cur @returns {Item} */
      const line = (name, s, set, cur) => {
        /** @param {TaskSize|null} [z] */
        const run = (z) => () => {
          const resize = z !== undefined && z !== (t.size ?? null);
          if (cur && !resize) return;
          const msg = [!cur && `Status: ${name}`, resize && (z ? `Size: ${sizeName(z)}` : "Size removed")].filter(Boolean).join(" · ");
          ctx.change(t, { ...(cur ? {} : set), ...(resize ? { size: z } : {}) }, msg);
        };
        if (!sized) return { v: name, l: name, ic: html`<${StatusIcon} t=${{ size: t.size, status: s }} sm />`, on: cur, run: run() };
        /** @type {(TaskSize|null)[]} */
        const zs = [...SIZES.map(([v]) => v), null];
        const cells = zs.map((z) => ({
          v: z ?? "", ic: html`<${StatusIcon} t=${{ size: z, status: s }} sm />`, on: cur && (t.size ?? null) === z,
          title: `${name} · ${sizeName(z)}`, run: run(z),
        }));
        return { v: name, l: name, on: cur, title: `${name} · keep ${sizeName(t.size).toLowerCase()}`, run: run(), cells };
      };
      if (!st.length) {
        return {
          single: true,
          title: t.title,
          items: /** @type {TaskStatus[]} */ (["todo", "in_progress", "blocked", "done", "cancelled"]).map((s) => line(STATUS[s], s, { status: s }, t.status === s)),
        };
      }
      /** @type {Item[]} */
      const items = [];
      let g = /** @type {string|null|undefined} */ (undefined);
      for (const s of st) {
        if (s.group !== g) {
          g = s.group;
          if (g) items.push({ head: g });
        }
        items.push(line(s.name, s.status ?? "todo", { status_option: s.name }, t.status_option ? t.status_option === s.name : false));
      }
      return { items, single: true, title: t.title, note: "This database's own statuses, from Notion" };
    }
    case "i-snooze": {
      const pick = /** @type {(until: string) => void} */ (req.pick);
      return { items: snoozeTimes(new Date()).map(([l, iso, n]) => ({ v: l, l, n, run: () => pick(iso) })), single: true, title: "Snooze until" };
    }
    case "t-pri": {
      if (!o) return { items: [] };
      /** @param {Priority} p */
      const pick = (p) => () => {
        if (draft) draft.set({ priority: p });
        else if (t && t.priority !== p) ctx.change(t, { priority: p }, `Priority: ${PRIORITY[p].toLowerCase()}`);
      };
      /** @type {Item[]} */
      const items = PRIS.map((p) => ({ v: p, l: PRIORITY[p], ic: html`<${PriBars} p=${p} />`, on: o.priority === p, run: pick(p) }));
      if (draft) items.push({ v: "none", l: PRIORITY.none, ic: html`<${PriBars} p=${null} />`, on: !o.priority, run: () => draft.set({ priority: null }) });
      return { items, single: true, title: t?.title, note: draft || o.priority ? null : "Atrium cannot clear a priority yet." };
    }
    case "t-due": {
      if (!o) return { items: [] };
      /** @param {string|null} d */
      const pick = (d) => {
        if (draft) draft.set({ due: d });
        else if (t && (t.due ?? null) !== d) ctx.change(t, d ? { due: d } : { clear_due: true }, d ? `Due ${dueWord(d, m.today)}` : "Date removed");
      };
      /** @type {Item[]} */
      const items = datePresets(m.today).map(([v, l]) => ({ v, l, n: shortDate(v), on: o.due === v, run: () => pick(v) }));
      if (!req.noClear) items.push({ v: "", l: "No date", on: !o.due, run: () => pick(null) });
      return { items, single: true, title: t?.title, date: pick };
    }
    case "t-who": {
      if (!o) return { items: [] };
      const ids = m.project(o.project).people;
      if (!ids.length) return { items: [], title: t?.title, note: "This database has no people field. Its tasks are yours." };
      /** @param {string} id */
      const toggle = (id) => () => {
        const now = draft ? draft.value.assignees : t?.assignees ?? [];
        const has = now.includes(id);
        const next = has ? now.filter((x) => x !== id) : [...now, id];
        if (draft) draft.set({ assignees: next });
        else if (t) ctx.change(t, { assignees: next }, has ? `${m.first(id)} taken off the task` : `Assigned to ${m.first(id)}`);
      };
      return {
        title: t?.title,
        items: ids.map((id) => ({ v: id, l: m.person(id) + (id === m.me ? " (me)" : ""), ic: html`<${Avatars} ids=${[id]} m=${m} />`, on: o.assignees.includes(id), run: toggle(id) })),
      };
    }
    case "t-move": {
      if (!t) return { items: [] };
      const others = m.live.filter((p) => p.id !== t.project);
      const why = others.map((p) => m.whyNotMove(t, p.id));
      /** @type {Item[]} */
      const items = others.map((p, i) => ({
        v: p.id, l: p.name, ic: html`<${PMark} m=${m} id=${p.id} />`, off: why[i], title: why[i] ?? `Move to ${p.name}`,
        run: () => ctx.move(t, p.id),
      }));
      const none = why.length > 0 && why.every((w) => w && w === why[0]);
      return {
        items,
        single: true,
        title: t.title,
        note: none ? why[0] : "The task stays in its Notion database; greyed projects cannot be named there.",
      };
    }
    case "t-size": {
      if (!t) return { items: [] };
      /** @type {Item[]} */
      const items = SIZES.map(([v, l, d]) => ({
        v, l, n: d, ic: html`<${StatusIcon} t=${{ size: v }} sm plain />`, on: t.size === v,
        run: () => t.size !== v && ctx.change(t, { size: v }, `Size: ${l}`),
      }));
      items.push({ v: "", l: "No size", ic: html`<${StatusIcon} t=${{}} sm plain />`, on: !t.size, run: () => t.size && ctx.change(t, { size: null }, "Size removed") });
      return { items, single: true, title: t.title, note: "The task's own effort, whether or not it has subtasks." };
    }
    case "t-parent": {
      if (!t) return { items: [] };
      // In its own database (Notion's sub-items), never itself or a task under it.
      const below = treeOf(m, t);
      const near = (/** @type {TaskItem} */ x) => isParent(x) || x.project === t.project;
      const cands = m.every
        .filter((x) => dbOfRef(x) === dbOfRef(t) && isOpen(x.status) && !below.has(x.ref) && x.ref !== t.parent?.ref && !x.ref.startsWith("new:"))
        .sort((a, b) => Number(near(b)) - Number(near(a)) || Number(isParent(b)) - Number(isParent(a)) || a.title.localeCompare(b.title));
      /** @type {Item[]} */
      const items = cands.map((x) => ({
        v: x.ref, l: pickLabel(m, x), find: pickLabel(m, x), ic: html`<${StatusIcon} t=${x} sm />`,
        n: x.project !== t.project ? m.project(x.project).name : undefined,
        run: () => ctx.change(t, { parent: x.ref }, `Made a subtask of ${short(x.title, 30)}`),
      }));
      if (t.parent) items.push({ v: "-", l: "No parent", ic: ICON.out, run: () => ctx.change(t, { parent: null }, `Moved out of ${short(t.parent?.title ?? "its parent", 30)}`) });
      return { items, single: true, title: t.title, find: "Find a task", note: cands.length ? "A subtask stays in its parent's Notion database." : "No other open task in this database." };
    }
    case "t-blocker": {
      if (!t) return { items: [] };
      // In its own database (Notion's dependencies). A task that waits for
      // it stays in the list, greyed, with the reason; siblings come first.
      const after = downstream(m, t);
      const mine = new Set((t.blocked_by ?? []).map((l) => l.ref));
      const cands = depCandidates(m, t, (x) => !mine.has(x.ref), after);
      const note = /** @type {{ name: string, value: string, writable: boolean }|null|undefined} */ (req.note);
      return {
        single: true, title: t.title, find: "Find a task, or type a new one",
        items: cands.map((x) => ({
          v: x.ref, l: pickLabel(m, x), find: pickLabel(m, x), ic: html`<${StatusIcon} t=${x} sm />`,
          n: x.project !== t.project ? m.project(x.project).name : undefined,
          off: after.has(x.ref) ? "It waits for this task, so it cannot block it" : null,
          run: () => addBlocker(ctx, t, x),
        })),
        more: (q) => {
          /** @type {Item[]} */
          const items = [{
            v: "+new", l: `New task “${short(q, 40)}” that this waits for`, ic: ICON.plus,
            run: () => void ctx.create({ title: q, database: dbOfRef(t), project: t.project ?? undefined, blocking: [t.ref] },
              { fresh: false, msg: `${short(t.title, 26)} waits for a new task: ${short(q, 26)}` }),
          }];
          if (note?.writable) {
            const was = note.value.trim();
            items.push({
              v: "+note", l: `Not a task: add “${short(q, 40)}” to ${propLabel(note.name)}`, ic: ICON.note,
              run: () => ctx.change(t, { properties: { [note.name]: was ? `${was}; ${q}` : q } }, `Waiting for ${short(q, 30)}`),
            });
          }
          return items;
        },
        note: cands.length ? "It waits until that task is done. Both stay in their Notion database." : "No other open task in this database: type one to create it.",
      };
    }
    case "t-blocks": {
      if (!t) return { items: [] };
      // Tasks that would wait for this one: not itself, nor one it waits for.
      const before = new Set([t.ref]);
      /** @param {TaskItem} x @param {number} d */
      const walk = (x, d) => {
        for (const l of x.blocked_by ?? []) {
          if (before.has(l.ref) || d > 30) continue;
          before.add(l.ref);
          const k = m.task(l.ref);
          if (k) walk(k, d + 1);
        }
      };
      walk(t, 0);
      const holds = new Set((t.blocking ?? []).map((l) => l.ref));
      const cands = depCandidates(m, t, (x) => x.writable && !holds.has(x.ref), before);
      return {
        single: true, title: t.title, find: "Find a task, or type a new one",
        items: cands.map((x) => ({
          v: x.ref, l: pickLabel(m, x), find: pickLabel(m, x), ic: html`<${StatusIcon} t=${x} sm />`,
          n: x.project !== t.project ? m.project(x.project).name : undefined,
          off: before.has(x.ref) ? "This task waits for it, so it cannot wait for this one" : null,
          run: () => addBlocker(ctx, x, t),
        })),
        more: (q) => [{
          v: "+new", l: `New task “${short(q, 40)}” that waits for this`, ic: ICON.plus,
          run: () => void ctx.create({ title: q, database: dbOfRef(t), project: t.project ?? undefined, blocked_by: [t.ref] },
            { fresh: false, msg: `A new task waits for ${short(t.title, 26)}: ${short(q, 26)}` }),
        }],
        note: cands.length ? "That task waits until this one is done." : "No other open task here can wait for it: type one to create it.",
      };
    }
    case "t-adopt": {
      if (!t) return { items: [] };
      const above = new Set([t.ref, ...chainOf(m, t).map((a) => a.ref)]);
      const mine = new Set((t.subtasks ?? []).map((l) => l.ref));
      const loose = (/** @type {TaskItem} */ x) => x.project === t.project && !x.parent;
      const cands = m.every
        .filter((x) => dbOfRef(x) === dbOfRef(t) && isOpen(x.status) && !above.has(x.ref) && !mine.has(x.ref) && x.writable && !x.ref.startsWith("new:"))
        .sort((a, b) => Number(loose(b)) - Number(loose(a)) || a.title.localeCompare(b.title));
      return {
        single: true, title: t.title, find: "Find a task",
        items: cands.map((x) => ({
          v: x.ref, l: pickLabel(m, x), find: pickLabel(m, x), ic: html`<${StatusIcon} t=${x} sm />`,
          n: x.project !== t.project ? m.project(x.project).name : undefined,
          run: () => ctx.change(x, { parent: t.ref }, `Added to ${short(t.title, 30)}`),
        })),
        note: cands.length ? "A task that has a parent leaves it." : "No other open task in this database.",
      };
    }
    case "t-add": {
      if (!t) return { items: [] };
      // The chips and details the task has no value for yet; each opens its own menu.
      const db = m.dbOf(t);
      const props = /** @type {PropertyInfo[]} */ (req.props ?? []);
      const add = /** @type {(p: PropertyInfo, at: MenuReq["at"]) => void} */ (req.add);
      /** @type {Item[]} */
      const items = [];
      /** @param {string} kind */
      const then = (kind) => () => ctx.menu({ ...req, kind });
      if (!t.priority) items.push({ v: "t-pri", l: "Priority", ic: html`<${PriBars} p="medium" />`, n: "P", run: then("t-pri") });
      if (!t.due) items.push({ v: "t-due", l: "Due date", ic: ICON.calendar, n: "D", run: then("t-due") });
      if (!(t.assignees ?? []).length && m.project(t.project).people.length) items.push({ v: "t-who", l: "Assign", ic: ICON.person, n: "A", run: then("t-who") });
      if (!t.size && db?.size_field) items.push({ v: "t-size", l: "Size", ic: html`<${StatusIcon} t=${{ size: "session" }} sm plain />`, run: then("t-size") });
      if (props.length) items.push({ head: "Details" }, ...props.map((p) => ({ v: `p:${p.name}`, l: propLabel(p.name), title: p.name, run: () => add(p, req.at) })));
      /** @type {Item[]} */
      const links = [];
      if (!t.parent && db?.subtask_field && !t.ref.startsWith("new:")) links.push({ v: "t-parent", l: "Part of…", ic: ICON.parent, run: then("t-parent") });
      if (db?.dependency_field && !t.ref.startsWith("new:")) links.push({ v: "t-blocker", l: "Blocked by…", ic: ICON.block, n: "B", run: then("t-blocker") });
      if (links.length) items.push({ head: "Links" }, ...links);
      return { items, single: true, title: t.title, note: items.length ? null : "Every property this task can have is set." };
    }
    case "t-prop": {
      // One of the database's other properties: its options, or dates.
      const p = /** @type {PropertyInfo} */ (req.prop);
      const set = /** @type {(v: unknown) => void} */ (req.set);
      const title = propLabel(p.name);
      if (p.type === "date") {
        const cur = /** @type {string|null} */ (req.value);
        /** @type {Item[]} */
        const items = datePresets(m.today).map(([v, l]) => ({ v, l, n: shortDate(v), on: cur === v, run: () => cur !== v && set(v) }));
        if (cur) items.push({ v: "", l: "No date", run: () => set(null) });
        return { items, single: true, title, date: set };
      }
      const opts = p.options ?? [];
      if (p.type === "multi_select") {
        // Several at once: the menu stays open and keeps its own list.
        const chosen = /** @type {string[]} */ (req.chosen);
        return {
          title,
          items: opts.map((o) => ({
            v: o.name, l: o.name, on: chosen.includes(o.name),
            run: () => {
              const i = chosen.indexOf(o.name);
              if (i >= 0) chosen.splice(i, 1);
              else chosen.push(o.name);
              set([...chosen]);
            },
          })),
          note: opts.length ? null : "This property has no options yet. Add them in Notion.",
        };
      }
      /** @type {Item[]} */
      const items = opts.map((o) => ({ v: o.name, l: o.name, on: req.value === o.name, run: () => req.value !== o.name && set(o.name) }));
      if (p.type === "select" && req.value) items.push({ v: "", l: "None", run: () => set(null) });
      return { items, single: true, title, note: opts.length ? null : "This property has no options yet. Add them in Notion." };
    }
    case "t-pr": {
      if (!draft) return { items: [] };
      return {
        single: true,
        items: m.live.filter((p) => p.writable).map((p) => ({ v: p.id, l: p.name, ic: html`<${PMark} m=${m} id=${p.id} />`, on: draft.value.project === p.id, run: () => draft.set({ project: p.id }) })),
      };
    }
    case "filter":
      return filterMenu(req, ctx);
    case "display": {
      const key = /** @type {string} */ (req.list);
      const L = ctx.lists[key];
      /** @param {string} head @param {[string, string][]} opts @param {string} cur @param {(v: string) => void} set @returns {Item[]} */
      const one = (head, opts, cur, set) => [{ head }, ...opts.map(([v, l]) => ({ v, l, on: cur === v, run: () => set(v) }))];
      return {
        items: [
          ...one("Group by", /** @type {[string, string][]} */ ([["status", "Status"], ["project", "Project"], ["priority", "Priority"], ["person", "Person"], ["due", "Due"]]).filter(([v]) => key !== "project" || v !== "project"), L.group, (v) => ctx.setList(key, { group: v })),
          ...one("Sort by", [["pri", "Priority"], ["upd", "Last edited"], ["due", "Due date"], ["title", "Title"]], L.sort, (v) => ctx.setList(key, { sort: v })),
          ...one("Rows", [["roomy", "Roomy"], ["compact", "Compact"]], ctx.ui.rows ?? "roomy", (v) => ctx.setUi("rows", v)),
        ],
      };
    }
    case "choice": {
      const opts = /** @type {[string, string][]} */ (req.options);
      const set = /** @type {(v: string) => void} */ (req.set);
      return { single: true, items: opts.map(([v, l]) => ({ v, l, on: req.value === v, run: () => set(v) })) };
    }
    case "n-to": {
      // Where a meeting note's summary goes (inbox.js GoesTo).
      const opts = /** @type {{ ref: string, title: string, start?: string }[]} */ (req.options);
      const set = /** @type {(v: string) => void} */ (req.set);
      /** @type {Item[]} */
      const items = opts.map((x) => ({ v: x.ref, l: x.title || "Untitled", ic: ICON.meeting, n: x.start ? clock(x.start) : "", on: req.value === x.ref, run: () => set(x.ref) }));
      if (opts.length) items.unshift({ head: "Notion entries that day" });
      items.push({ head: opts.length ? "Or" : "No Notion entry that day" }, { v: "new", l: "Create a new calendar entry", ic: ICON.plus, on: req.value === "new", run: () => set("new") });
      return { items, single: true, title: "Goes to" };
    }
    case "focus":
      return focusMenu(ctx);
    case "p-icon":
      return { items: [], custom: html`<${IconPicker} ctx=${ctx} id=${/** @type {string} */ (req.project)} />` };
    case "p-group": {
      const P = m.project(/** @type {string} */ (req.project));
      /** @param {string} g */
      const move = (g) => () => {
        if (g === P.group) return;
        const prefs = structuredClone(ctx.prefs);
        let name = ctx.prefs.groups.find((x) => x.id === g)?.name;
        if (g === "__new") {
          g = `g${Date.now().toString(36)}`;
          name = "New group";
          prefs.groups.push({ id: g, name, account: P.account });
        }
        prefs.projects[P.id] = { ...prefs.projects[P.id], group: g || null };
        ctx.savePrefs(prefs, g ? `${P.name} moved to ${name}` : `${P.name} taken out of its group`);
      };
      return {
        single: true,
        items: [
          ...ctx.prefs.groups.filter((g) => g.account === P.account).map((g) => ({ v: g.id, l: g.name, on: P.group === g.id, run: move(g.id) })),
          { v: "", l: "No group", on: !P.group, run: move("") },
          { v: "__new", l: "New group…", run: move("__new") },
        ],
      };
    }
  }
  return { items: [] };
}

/** "today", "tomorrow", "friday", "on mon 23 nov". @param {string} d @param {string} today */
export function dueWord(d, today) {
  const n = Math.round((Date.parse(d) - Date.parse(today)) / 864e5);
  if (n === 0) return "today";
  if (n === 1) return "tomorrow";
  if (n > 1 && n < 7) return ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"][dow(d)];
  return `on ${shortDate(d)}`;
}

/** The list's Filter: person, status, priority and due, in two columns. @param {MenuReq} req @param {Ctx} ctx @returns {Built} */
function filterMenu(req, ctx) {
  const { m } = ctx;
  const key = /** @type {string} */ (req.list);
  const L = ctx.lists[key];
  const base = /** @type {TaskItem[]} */ (req.base);
  /** @param {"who"|"s"|"p"|"due"} f @param {string} v */
  const flip = (f, v) => () => {
    const set = new Set(L[f]);
    set.has(v) ? set.delete(v) : set.add(v);
    ctx.setList(key, { [f]: set });
  };
  const ids = [...new Set(base.flatMap((t) => t.assignees ?? []))].sort((a, b) => (a === m.me ? -1 : b === m.me ? 1 : m.first(a).localeCompare(m.first(b))));
  if (m.me && !ids.includes(m.me)) ids.unshift(m.me);
  /** @type {Item[]} */
  const items = [{ head: "Person" }];
  for (const id of ids) {
    const n = base.filter((t) => (id === m.me ? m.isMine(t) : (t.assignees ?? []).includes(id))).length;
    items.push({ v: id, l: m.person(id) + (id === m.me ? " (me)" : ""), ic: html`<${Avatars} ids=${[id]} m=${m} />`, n, on: L.who.has(id), run: flip("who", id) });
  }
  const loose = base.filter((t) => !(t.assignees ?? []).length && !m.isMine(t)).length;
  items.push({ v: "-", l: "Unassigned", ic: html`<span class="av"><i>?</i></span>`, n: loose, on: L.who.has("-"), run: flip("who", "-") });
  items.push({ head: "Status" });
  for (const s of /** @type {import("../types/views").TaskStatus[]} */ (["in_progress", "todo", "blocked", "done"])) {
    items.push({ v: s, l: STATUS[s], ic: html`<${StatusIcon} t=${{ status: s }} sm />`, on: L.s.has(s), run: flip("s", s) });
  }
  items.push({ head: "Priority" });
  for (const p of [...PRIS, "none"]) {
    const n = base.filter((t) => (t.priority ?? "none") === p).length;
    items.push({ v: p, l: PRIORITY[/** @type {Priority|"none"} */ (p)], ic: html`<${PriBars} p=${p === "none" ? null : p} />`, n, on: L.p.has(p), run: flip("p", p) });
  }
  items.push({ head: "Due" });
  for (const [v, l] of Object.entries(DUE)) {
    items.push({ v, l, n: base.filter((t) => bucketOf(t, m.today) === v).length, on: L.due.has(v), run: flip("due", v) });
  }
  return { items, cols: true };
}

/** @param {TaskItem} t @param {string} today */
const bucketOf = (t, today) => (!t.due ? "none" : t.due < today ? "overdue" : t.due === today ? "today" : t.due <= addDays(today, 7) ? "week" : "later");

/** The project filter: a tick means shown; "Only" leaves just that line. @param {Ctx} ctx @returns {Built} */
function focusMenu(ctx) {
  const { m } = ctx;
  const has = (/** @type {string} */ i) => !m.focus.size || m.focus.has(i);
  /** @param {string[]} ids @returns {boolean|"mixed"} */
  const mark = (ids) => (ids.every(has) ? true : ids.some(has) ? "mixed" : false);
  /** @type {Item[]} */
  const items = [{ v: "all", l: html`<b>All projects</b>`, n: m.openIn(m.live.map((p) => p.id)), on: !m.focus.size, run: () => ctx.setFocus("all") }];
  for (const a of m.tree) {
    const ids = idsOf(m.tree, "account", a.account);
    if (!ids.length) continue;
    items.push({ v: `a:${a.account}`, l: html`<span class="caps">${a.account}</span>`, n: m.openIn(ids), on: mark(ids), cls: "mhead",
      run: () => ctx.setFocus("account", a.account), only: () => ctx.setFocus("account", a.account, true), title: a.account });
    for (const g of a.groups.filter((g) => g.projects.length)) {
      const gids = g.projects.map((p) => p.id);
      items.push({ v: `g:${g.id}`, l: html`<b>${g.name}</b>`, ic: ICON.projects, n: m.openIn(gids), on: mark(gids), ind: 1,
        run: () => ctx.setFocus("group", g.id), only: () => ctx.setFocus("group", g.id, true), title: g.name });
      for (const p of g.projects) {
        items.push({ v: p.id, l: p.name, ic: html`<${PMark} m=${m} id=${p.id} />`, n: m.openIn([p.id]), on: mark([p.id]), ind: 2,
          run: () => ctx.setFocus("project", p.id), only: () => ctx.setFocus("project", p.id, true), title: p.name });
      }
    }
    for (const p of a.projects) {
      items.push({ v: p.id, l: p.name, ic: html`<${PMark} m=${m} id=${p.id} />`, n: m.openIn([p.id]), on: mark([p.id]), ind: 1,
        run: () => ctx.setFocus("project", p.id), only: () => ctx.setFocus("project", p.id, true), title: p.name });
    }
  }
  return {
    items,
    title: focusLabel(m.tree, m.focus),
    note: html`Tick what to show. “Only” shows just that line. Names, groups and archiving are in <button class="lnk" onClick=${() => { ctx.closeMenu(); ctx.go("settings"); }}>Settings</button>`,
  };
}

/** A project's icon and colour. @param {{ ctx: Ctx, id: string }} p */
function IconPicker({ ctx, id }) {
  const P = ctx.m.project(id);
  /** @param {"icon"|"color"} f @param {string|number|null} v */
  const set = (f, v) => {
    if ((f === "icon" ? P.icon || null : P.color) === v) return;
    const prefs = structuredClone(ctx.prefs);
    prefs.projects[id] = { ...prefs.projects[id], [f]: v };
    ctx.savePrefs(prefs, `${P.name}: ${f === "color" ? "colour" : "icon"} changed`);
  };
  const c = `--c:var(--p${P.color})`;
  return html`<span class="caps">Icon</span>
    <div class="igrid">
      <button class=${P.icon ? "" : "on"} onClick=${() => set("icon", null)} title="No icon"><span class="sq" style=${c}></span></button>
      ${Object.entries(PROJECT_ICONS).map(
        ([k, d]) => html`<button key=${k} class=${P.icon === k ? "on" : ""} onClick=${() => set("icon", k)} title=${k} aria-label=${k}>
          <span class="pic" style=${c}><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" dangerouslySetInnerHTML=${{ __html: d }}></svg></span></button>`,
      )}
    </div>
    <span class="caps">Colour</span>
    <div class="swatches">
      ${[1, 2, 3, 4, 5, 6, 7, 8].map((n) => html`<button key=${n} class=${P.color === n ? "on" : ""} style=${`--c:var(--p${n})`} onClick=${() => set("color", n)} aria-label=${`Colour ${n}`}></button>`)}
    </div>`;
}

/** A line that opens the phone's own date picker. @param {{ onPick: (d: string) => void }} p */
function PickDate({ onPick }) {
  const ref = useRef(/** @type {HTMLInputElement|null} */ (null));
  const open = () => {
    const el = ref.current;
    if (!el) return;
    try {
      el.showPicker();
    } catch {
      el.focus();
    }
  };
  return html`<button class="mi" onClick=${open}>${ICON.calendar}<span class="l">Pick a date…</span></button>
    <input type="date" class="hidden-date" ref=${ref} tabindex="-1" aria-hidden="true"
      onChange=${(/** @type {any} */ e) => e.currentTarget.value && onPick(e.currentTarget.value)} />`;
}

/**
 * The open menu.
 * @param {{ req: MenuReq, ctx: Ctx, onClose: () => void }} p
 */
export function Menu({ req, ctx, onClose }) {
  const built = build(req, ctx);
  const narrow = ctx.tier === "narrow";
  const ref = useRef(/** @type {HTMLDivElement|null} */ (null));
  const [q, setQ] = useState("");
  const [pos, setPos] = useState(/** @type {{ left: number, top: number }|null} */ (null));
  const at = req.at;
  // Where it goes: under what opened it, inside the window.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || narrow) return;
    const r = at instanceof HTMLElement ? at.getBoundingClientRect() : { left: at.x, bottom: at.y, top: at.y };
    let left = r.left;
    let top = r.bottom + 4;
    if (left + el.offsetWidth > innerWidth - 8) left = Math.max(8, innerWidth - el.offsetWidth - 8);
    if (top + el.offsetHeight > innerHeight - 8) top = Math.max(8, Math.min(r.top - el.offsetHeight - 4, innerHeight - el.offsetHeight - 8));
    setPos({ left, top });
  }, [req.kind, req.ref]);
  // A press outside only closes it: the click it ends is swallowed, so it
  // does not also hit what lies under the sheet. One on what opened it is
  // that button's own click (which toggles).
  useEffect(() => {
    const down = (/** @type {PointerEvent} */ e) => {
      const t = /** @type {Node} */ (e.target);
      if (ref.current?.contains(t) || (at instanceof HTMLElement && at.contains(t))) return;
      HELD.eat = true;
      onClose();
    };
    document.addEventListener("pointerdown", down, true);
    return () => document.removeEventListener("pointerdown", down, true);
  }, [at, onClose]);
  // The first line takes the focus once the menu is placed (a hidden one cannot).
  useEffect(() => {
    if (narrow || !pos) return;
    const first = ref.current?.querySelector("input, button.mi");
    /** @type {HTMLElement|null|undefined} */ (first)?.focus({ preventScroll: true });
  }, [!!pos, req.kind, req.ref]);
  const got = built.date && q.trim() ? parseDate(q, ctx.m.today) : null;
  const needle = built.find ? q.trim().toLowerCase() : "";
  // Lines made from what was typed (a new task by that name), after the matches.
  const more = built.more && q.trim() ? built.more(q.trim()) : [];
  /** @param {Item} it */
  const hidden = (it) => !!needle && "v" in it && it.find !== undefined && !it.find.toLowerCase().includes(needle);
  /** @param {Item|Cell} it */
  const pick = (it) => {
    if (!("run" in it)) return;
    // Closed first, so a line that opens another menu (Status…) keeps it open.
    if (built.single) onClose();
    it.run();
  };
  /** @param {KeyboardEvent} e */
  const keys = (e) => {
    const on = /** @type {HTMLElement|null} */ (document.activeElement);
    const grid = on?.closest(".mgrid");
    if (grid && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      e.preventDefault();
      const all = [...grid.querySelectorAll("button")];
      /** @type {HTMLElement|undefined} */ (all[Math.max(0, Math.min(all.length - 1, all.indexOf(/** @type {HTMLButtonElement} */ (on)) + (e.key === "ArrowRight" ? 1 : -1)))])?.focus();
      return;
    }
    // From a cell, up and down keep to its column.
    if (grid && on?.classList.contains("cell") && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      const rows = [...(ref.current?.querySelectorAll(".mgrid") ?? [])];
      const col = [...grid.querySelectorAll("button.cell")].indexOf(/** @type {HTMLButtonElement} */ (on));
      const next = rows[(rows.indexOf(grid) + (e.key === "ArrowDown" ? 1 : -1) + rows.length) % rows.length];
      /** @type {HTMLElement|undefined} */ (next?.querySelectorAll("button.cell")[col])?.focus();
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const all = [...(ref.current?.querySelectorAll("input, button.mi, button.only") ?? [])];
      const i = all.indexOf(/** @type {Element} */ (document.activeElement));
      const next = all[(i + (e.key === "ArrowDown" ? 1 : -1) + all.length) % all.length];
      /** @type {HTMLElement|undefined} */ (next)?.focus();
    }
  };
  let secs = 0;
  /** @type {unknown[]} */
  const out = [];
  /** @type {unknown[]} */
  let cur = [];
  const flush = () => {
    if (cur.length) out.push(built.cols ? html`<div class="psec" key=${secs++}>${cur}</div>` : cur);
    cur = [];
  };
  for (const it of built.items) {
    if (hidden(it)) continue;
    if ("head" in it) {
      flush();
      cur.push(html`<span class="caps" key=${`h${it.head}`}>${it.head}</span>`);
      continue;
    }
    const tick = it.on === true ? "✓" : it.on === "mixed" ? "–" : "";
    const line = html`<button key=${it.v} class=${`mi${it.cls ? ` ${it.cls}` : ""}${it.off ? " off" : ""}`} role=${built.single ? "menuitemradio" : "menuitemcheckbox"}
        aria-checked=${it.on === "mixed" ? "mixed" : !!it.on} style=${it.ind ? `padding-left:${8 + it.ind * 14}px` : undefined}
        aria-disabled=${it.off ? "true" : undefined} title=${it.off ?? (it.cells ? it.title : undefined)}
        onClick=${() => (it.off ? ctx.toast(it.off) : pick(it))}>
      <span class="tick">${tick}</span>${it.ic}<span class="l">${it.l}</span>${it.n !== undefined && it.n !== "" && !(narrow && req.kind === "ctx") ? html`<em>${it.n}</em>` : null}
    </button>`;
    if (it.cells) {
      cur.push(html`<div class=${`mgrid${it.on ? " on" : ""}`} key=${`g${it.v}`}>
        <span class="cells">${it.cells.map((c) => html`<button key=${c.v} class=${`cell${c.on ? " on" : ""}`} role="menuitemradio" aria-checked=${!!c.on}
          aria-label=${c.title} title=${c.title} onClick=${() => pick(c)}>${c.ic}</button>`)}</span>${line}</div>`);
      continue;
    }
    cur.push(it.only ? html`<div class="mrow" key=${`r${it.v}`}>${line}<button class="only" onClick=${it.only} aria-label=${`Show only ${it.title ?? ""}`}>Only</button></div>` : line);
  }
  flush();
  if (more.length) {
    out.push(html`<div class="psep" key="psep"></div>`);
    for (const it of more) {
      if (!("run" in it)) continue;
      out.push(html`<button key=${it.v} class="mi more" role="menuitem" onClick=${() => pick(it)}><span class="tick"></span>${it.ic}<span class="l">${it.l}</span></button>`);
    }
  }
  const style = narrow ? undefined : pos ? `left:${pos.left}px;top:${pos.top}px` : "visibility:hidden;left:0;top:0";
  return html`
    ${narrow && html`<div class="scrim"></div>`}
    <div class=${`pop${built.cols ? " cols" : ""}`} ref=${ref} style=${style} role="menu" onKeyDown=${keys}
      onClick=${(/** @type {Event} */ e) => e.stopPropagation()}>
      ${narrow && built.title && html`<div class="shead">${built.title}</div>`}
      ${built.date &&
      html`<div class="pin">
        <input value=${q} placeholder="Type a date: fri, 21 nov, +3d" aria-label="Type a date" autocomplete="off" enterkeyhint="done"
          onInput=${(/** @type {any} */ e) => setQ(e.currentTarget.value)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
            if (e.key === "Enter" && got && built.date) {
              e.preventDefault();
              built.date(got);
              onClose();
            }
          }} />
        <span class=${got ? "" : "no"}>${q.trim() ? (got ? `↵ ${shortDate(got)}` : "not a date") : ""}</span>
      </div>`}
      ${built.date && (narrow || TOUCH) && html`<${PickDate} onPick=${(/** @type {string} */ d) => { built.date?.(d); onClose(); }} />`}
      ${built.find &&
      html`<div class="pin">
        <input value=${q} placeholder=${built.find} aria-label=${built.find} autocomplete="off" enterkeyhint="search"
          onInput=${(/** @type {any} */ e) => setQ(e.currentTarget.value)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
            const first = built.items.find((it) => "run" in it && !hidden(it) && !it.off) ?? more.find((it) => "run" in it);
            if (e.key === "Enter" && first) {
              e.preventDefault();
              pick(first);
            }
          }} />
      </div>`}
      ${built.custom}
      ${out}
      ${built.note && html`<span class="pnote">${built.note}</span>`}
      ${narrow && html`<button class="mi cancel" onClick=${onClose}>${built.single ? "Cancel" : "Done"}</button>`}
    </div>`;
}

export { focusLabel };
