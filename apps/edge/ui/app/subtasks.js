// @ts-check
// A task's subtasks in its pane (ADR 0022): progress, the open subtasks in
// their order (drag to reorder, which writes the parent's Sub-items in
// that order) and the finished ones folded after them, a sub-parent's own
// subtasks inline, a line to add one, and the offer to turn the notes'
// to-dos into subtasks.

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { dueLabel, isOpen, pl, short } from "./format.js";
import { dueCls } from "./model.js";
import { ICON, PendingTag, subtasksOf } from "./parts.js";
import { isParent, isReady, Minibar, progressOf, StatusIcon } from "./sizes.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").TaskBody} TaskBody
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** The task whose pane opens with the line to add subtasks. */
const ADDING = { ref: "" };

/** Opens a task's pane ready to add subtasks. @param {Ctx} ctx @param {TaskItem} t */
export function addSubtasksTo(ctx, t) {
  ADDING.ref = t.ref;
  ctx.select({ kind: "task", ref: t.ref });
  setTimeout(() => /** @type {HTMLElement|null} */ (document.getElementById("subtask-add"))?.focus());
}

/** Notes whose to-dos were kept as notes, for this session. */
const KEPT = new Set();

/** A top-level to-do line: `- [ ] text` or `- [x] text`. */
const TODO = /^[-*] \[( |x|X)\] (.+)$/;

/**
 * The to-dos at the top level of a body, and the body without them (each
 * with the lines nested under it).
 * @param {string} md @returns {{ items: { title: string, done: boolean }[], rest: string }}
 */
export function topTodos(md) {
  /** @type {{ title: string, done: boolean }[]} */
  const items = [];
  const keep = [];
  let inTodo = false;
  let fence = false;
  for (const line of md.split("\n")) {
    if (/^(```|~~~)/.test(line)) fence = !fence;
    const m = !fence && line.match(TODO);
    if (m) {
      items.push({ title: m[2].trim(), done: m[1] !== " " });
      inTodo = true;
      continue;
    }
    if (inTodo && /^\s+\S/.test(line)) continue;
    inTodo = false;
    keep.push(line);
  }
  const rest = keep.join("\n").replace(/\n{3,}/g, "\n\n").trim();
  return { items, rest: rest ? `${rest}\n` : "" };
}

/**
 * The Subtasks section.
 * @param {{ t: TaskItem, ctx: Ctx, body: TaskBody|null|undefined, ro: boolean, canLink: boolean }} p
 */
export function Subtasks({ t, ctx, body, ro, canLink }) {
  const { m } = ctx;
  const [adding, setAdding] = useState(() => ADDING.ref === t.ref);
  const [title, setTitle] = useState("");
  const [open, setOpen] = useState(/** @type {Set<string>} */ (new Set()));
  // The parents whose finished subtasks are unfolded.
  const [doneOpen, setDoneOpen] = useState(/** @type {Set<string>} */ (new Set()));
  const [drag, setDrag] = useState(/** @type {{ ref: string, parent: string }|null} */ (null));
  const [, bump] = useState(0);
  useEffect(() => {
    if (ADDING.ref === t.ref) ADDING.ref = "";
  }, []);
  const input = useRef(/** @type {HTMLInputElement|null} */ (null));
  const kids = subtasksOf(m, t);
  const parent = kids.length > 0;
  const { done, total } = progressOf(t);
  const editable = !ro && canLink;
  // The notes' to-dos can become subtasks, if the body can be rewritten without them.
  const todos = body && body.editable && editable && !KEPT.has(t.ref) ? topTodos(body.markdown) : null;
  const offer = todos && todos.items.length > 0 ? todos : null;
  if (!parent && !adding && !offer) {
    return editable
      ? html`<button class="act" id="task-subadd" onClick=${() => { setAdding(true); setTimeout(() => input.current?.focus()); }}>${ICON.split} Add subtasks</button>`
      : null;
  }
  const add = () => {
    const v = title.trim();
    if (!v) return;
    setTitle("");
    ctx.create({ title: v, parent: t.ref, project: t.project ?? undefined }, { fresh: false, msg: `Subtask added to ${short(t.title, 26)}: ${short(v, 26)}` });
  };
  /** @param {TaskItem} k @param {TaskItem} under @param {number} depth @returns {unknown} */
  const line = (k, under, depth) => {
    const sub = isParent(k);
    const kp = progressOf(k);
    const closed = !isOpen(k.status);
    const expanded = sub && open.has(k.ref);
    const full = m.task(k.ref);
    const kro = !k.writable || k.ref.startsWith("new:");
    const icon = (/** @type {MouseEvent} */ e) => {
      e.stopPropagation();
      if (sub && isReady(k)) ctx.finish(k);
      else if (sub && !closed) setOpen((s) => { const n = new Set(s); n.has(k.ref) ? n.delete(k.ref) : n.add(k.ref); return n; });
      else ctx.tick(k, e.shiftKey);
    };
    // Dragging reorders a task among its siblings, which rewrites their parent's order.
    const canDrag = editable && under.writable && ctx.tier !== "narrow" && !k.ref.startsWith("new:");
    const dnd = canDrag
      ? {
          draggable: true,
          onDragStart: (/** @type {DragEvent} */ e) => {
            e.dataTransfer?.setData("text/plain", k.ref);
            if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
            setDrag({ ref: k.ref, parent: under.ref });
          },
          onDragEnd: () => setDrag(null),
          onDragOver: (/** @type {DragEvent} */ e) => {
            if (!drag || drag.parent !== under.ref || drag.ref === k.ref) return;
            e.preventDefault();
            /** @type {HTMLElement} */ (e.currentTarget).classList.add("over");
          },
          onDragLeave: (/** @type {DragEvent} */ e) => /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over"),
          onDrop: (/** @type {DragEvent} */ e) => {
            /** @type {HTMLElement} */ (e.currentTarget).classList.remove("over");
            if (!drag || drag.parent !== under.ref || drag.ref === k.ref) return;
            e.preventDefault();
            const was = (under.subtasks ?? []).map((l) => l.ref);
            const order = was.filter((r) => r !== drag.ref);
            order.splice(order.indexOf(k.ref), 0, drag.ref);
            setDrag(null);
            if (order.join() !== was.join()) ctx.change(under, { subtasks: order }, `Subtasks of ${short(under.title, 30)} reordered`);
          },
        }
      : {};
    return html`<div key=${k.ref} class=${`krow${sub ? " feat" : ""}${closed ? " done" : ""}${drag?.ref === k.ref ? " dragging" : ""}`} style=${`--d:${depth}`} ...${dnd}>
        ${canDrag ? html`<span class="grip" title="Drag to reorder">${ICON.grip}</span>` : html`<span class="grip"></span>`}
        <${StatusIcon} t=${k} sm onClick=${icon} disabled=${kro}
          label=${sub && !closed ? (isReady(k) ? undefined : `${kp.done} of ${kp.total} subtasks done: click to ${expanded ? "fold" : "show"} them`) : undefined} />
        <button class="stt" onClick=${() => ctx.follow(k.ref)} title="Open">${k.title || "Untitled"}</button>
        ${t.next?.ref === k.ref && html`<span class="nexttag">Next</span>`}
        <${PendingTag} mark=${ctx.mark(k.ref)} />
        ${sub && html`<span class="tagn">${kp.done}/${kp.total}</span>`}
        ${k.due && html`<span class=${`tagn due ${dueCls(k, m.today)}`}>${dueLabel(k.due, m.today)}</span>`}
      </div>
      ${expanded && full && lines(subtasksOf(m, full), full, depth + 1)}`;
  };
  /** The open ones in order, then the finished ones folded into one line. @param {TaskItem[]} ks @param {TaskItem} under @param {number} depth @returns {unknown} */
  const lines = (ks, under, depth) => {
    const closed = ks.filter((k) => !isOpen(k.status));
    const shown = doneOpen.has(under.ref);
    const flip = () => setDoneOpen((s) => { const n = new Set(s); n.has(under.ref) ? n.delete(under.ref) : n.add(under.ref); return n; });
    return html`${ks.filter((k) => isOpen(k.status)).map((k) => line(k, under, depth))}
      ${closed.length > 0 &&
      html`<button class="krow kdone" style=${`--d:${depth}`} onClick=${flip} aria-expanded=${shown}>
        <span class="grip"></span><span class=${`chev${shown ? " open" : ""}`}>${ICON.right}</span>${closed.length} done</button>`}
      ${shown && closed.map((k) => line(k, under, depth))}`;
  };
  const make = () => {
    if (!offer || !body) return;
    ctx.makeSubtasks(t, offer.items, { markdown: offer.rest, version: body.version, was: body.markdown });
  };
  return html`<section class="steps">
    <h4 class="caps">Subtasks
      ${total > 0 && html`<${Minibar} t=${t} /><span class="pc">${done} of ${total}</span>`}
      <span class="grow"></span>
      ${editable && html`<button class="mini" onClick=${(/** @type {Event} */ e) => ctx.menu({ kind: "t-adopt", at: /** @type {HTMLElement} */ (e.currentTarget), ref: t.ref })}>Add existing…</button>`}
    </h4>
    ${offer &&
    html`<div class="promote">${ICON.todos}<div>The notes hold ${offer.items.length} ${pl(offer.items.length, "to-do")}. Make them subtasks? Each becomes a Notion sub-item, in this order, and leaves the notes.
        <div class="acts"><button class="btn primary sm" onClick=${make}>Make ${offer.items.length} ${pl(offer.items.length, "subtask")}</button>
          <button class="btn quiet sm" onClick=${() => { KEPT.add(t.ref); bump((n) => n + 1); }}>Keep as notes</button></div></div></div>`}
    ${(parent || adding || editable) &&
    html`<div class="slist">
      ${lines(kids, t, 0)}
      ${editable &&
      html`<div class="sadd">${ICON.plus}<input id="subtask-add" ref=${input} value=${title} placeholder=${parent ? "Add a subtask" : "Add the first subtask"}
          onInput=${(/** @type {any} */ e) => setTitle(e.currentTarget.value)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              add();
            } else if (e.key === "Escape" && title) {
              e.stopPropagation();
              setTitle("");
            }
          }} /><kbd>↵</kbd></div>`}
    </div>`}
  </section>`;
}
