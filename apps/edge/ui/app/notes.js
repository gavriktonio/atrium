// @ts-check
// A task's page body: the reader (Markdown) and the block editor
// (BodyEditor), both over the dialect in blocks.js (ADR 0021). The editor
// works like Notion's: `/` opens a menu of block types, Markdown at the
// start of a line turns it into a block (`# `, `- `, `[] `, `> ` for a
// toggle, `" ` for a quote, ``` ``` ```, `---`, `$$`), Enter splits a
// block, Backspace at its start undoes its type, then merges it, and Tab
// nests it. A block's text is inline Markdown, shown formatted unless the
// block has the caret; ⌘B, ⌘I, ⌘U, ⌘E, ⌘⇧S and ⌘K format the selection.
// A drag past a block's edge selects whole blocks (so do ⇧-click, ⇧↑/⇧↓ at
// a block's edge, ⌘A twice and the handle's Select, which on a touch
// screen then grows by taps): they copy and cut as Markdown, and delete,
// nest, duplicate or are pasted over together.

import { html, useEffect, useLayoutEffect, useRef, useState } from "../vendor/preact-htm.js";
import { block, holds, inlineRuns, isList, isMedia, MAX_DEPTH, parse, parseTree, plainText, serialize, TEXTUAL, toTree } from "./blocks.js";
import { shortDate } from "./format.js";
import { ICON, StatusBox, TOUCH } from "./parts.js";

/**
 * @typedef {import("./parts.js").Ctx} Ctx
 * @typedef {import("./blocks.js").Block} Block
 * @typedef {import("./blocks.js").BlockType} BlockType
 * @typedef {import("./blocks.js").Tree} Tree
 * @typedef {{ t?: BlockType, act?: "date"|"select"|"delete"|"duplicate"|"up"|"down", label: string, hint?: string, keys: string }} Item
 */

/** Checklist items in a Markdown body. @param {string} md */
export function checklist(md) {
  const total = (md.match(/^\s*[-*] \[[ xX]\]/gm) ?? []).length;
  const done = (md.match(/^\s*[-*] \[[xX]\]/gm) ?? []).length;
  return total ? { total, done } : null;
}

// ---- reading ----

/** A date mention's text. @param {string} start @param {string} [end] */
const dateText = (start, end) => {
  /** @param {string} d */
  const one = (d) => (/^\d{4}-\d\d-\d\d/.test(d) ? `${shortDate(d.slice(0, 10))}${d.length > 10 ? ` ${d.slice(11, 16)}` : ""}` : d);
  return end ? `${one(start)} → ${one(end)}` : one(start);
};

/** @param {string} url */
const host = (url) => {
  try {
    return new URL(url).host.replace(/^www\./, "");
  } catch {
    return url;
  }
};

/**
 * Inline Markdown, formatted. Links and page mentions open only when
 * `ctx` is given (not in the editor, where a press edits the block).
 * @param {string} text @param {Ctx|null} ctx @returns {unknown[]}
 */
export function inline(text, ctx) {
  /** @param {string} url @param {unknown} body @param {string} [cls] */
  const link = (url, body, cls = "") =>
    ctx && /^https:/.test(url)
      ? html`<a href="#" class=${cls} title=${url} onClick=${(/** @type {Event} */ e) => { e.preventDefault(); ctx.open(url); }}>${body}</a>`
      : html`<span class=${`a ${cls}`}>${body}</span>`;
  return inlineRuns(text).flatMap((r) => {
    /** @type {unknown} */
    let v = r.text.includes("\n") ? r.text.split("\n").flatMap((l, k) => (k ? [html`<br />`, l] : [l])) : r.text;
    const mt = r.mention;
    if (mt?.kind === "date") v = html`<span class="mention date">${dateText(mt.start ?? "", mt.end)}</span>`;
    else if (mt?.kind === "user") v = html`<span class="mention">${r.text}</span>`;
    else if (mt) v = link(`https://www.notion.so/${mt.id}`, r.text, "mention");
    else if (r.eq) v = html`<span class="eq">${r.text}</span>`;
    else if (r.code) v = html`<code>${v}</code>`;
    if (r.u) v = html`<u>${v}</u>`;
    if (r.i) v = html`<i>${v}</i>`;
    if (r.b) v = html`<b>${v}</b>`;
    if (r.s) v = html`<s>${v}</s>`;
    if (r.link) v = link(r.link, v);
    if (r.color) v = html`<span class=${`c-${r.color}`}>${v}</span>`;
    return [v];
  });
}

const MEDIA_LABEL = { image: "Image", video: "Video", audio: "Audio", pdf: "PDF", file: "File", bookmark: "Bookmark", embed: "Embed" };

/** A file, bookmark or embed: a card that opens it. @param {{ b: Block, ctx: Ctx|null }} p */
function MediaCard({ b, ctx }) {
  const url = b.url ?? "";
  const label = /** @type {Record<string, string>} */ (MEDIA_LABEL)[b.type];
  const body = html`<span class="caps">${label}</span><b>${b.text ? plainText(b.text) : host(url)}</b>${b.text && html`<span class="faint">${host(url)}</span>`}`;
  return ctx && /^https:/.test(url)
    ? html`<a class="mcard" href="#" title=${url} onClick=${(/** @type {Event} */ e) => { e.preventDefault(); ctx.open(url); }}>${body}${ICON.ext}</a>`
    : html`<div class="mcard">${body}</div>`;
}

/** @param {{ b: Block, ctx: Ctx|null }} p */
function TableView({ b, ctx }) {
  const rows = b.rows ?? [];
  return html`<div class="tbl"><table>${rows.map((r, i) => html`<tr key=${i}>${r.map((c, j) =>
    (b.header && i === 0) || (b.headerCol && j === 0) ? html`<th key=${j}>${inline(c, ctx)}</th>` : html`<td key=${j}>${inline(c, ctx)}</td>`)}</tr>`)}</table></div>`;
}

/**
 * The page body, rendered: every block the dialect holds. To-dos can be
 * ticked when `onCheck` is given (it gets the item's line in `md`).
 * @param {{ md: string, ctx: Ctx, onCheck?: (line: number) => void }} p
 */
export function Markdown({ md, ctx, onCheck }) {
  const trees = parseTree(md);
  /** @type {{ level: number, text: string }[]} */
  const heads = [];
  /** @param {Tree[]} ts */
  const collect = (ts) => ts.forEach((t) => {
    const m = t.b.type.match(/^t?h(\d)$/);
    if (m) heads.push({ level: Number(m[1]), text: plainText(t.b.text) });
    collect(t.children);
  });
  collect(trees);
  /** @param {Tree[]} ts @returns {unknown[]} */
  const view = (ts) => {
    let n = 0;
    return ts.map(({ b, children }, k) => {
      n = b.type === "number" ? n + 1 : 0;
      const kids = children.length ? html`<div class="kids">${view(children)}</div>` : null;
      const text = inline(b.text, ctx);
      switch (b.type) {
        case "p":
          return html`<p key=${k}>${text}</p>`;
        case "h1":
        case "h2":
        case "h3":
          return html`<div key=${k} class=${`mh l${b.type[1]}`}>${text}</div>`;
        case "th1":
        case "th2":
        case "th3":
        case "toggle":
          return html`<details key=${k} class="tg" open=${b.type !== "toggle"}>
            <summary><span class=${b.type === "toggle" ? "" : `mh l${b.type[2]}`}>${text}</span></summary>${kids}</details>`;
        case "bullet":
        case "number":
        case "todo": {
          const on = b.type === "todo" && !!b.checked;
          const line = b.line ?? -1;
          return html`<div key=${k}><div class=${`li${on ? " on" : ""}`}>
            ${b.type === "todo"
              ? html`<${StatusBox} s=${on ? "done" : "todo"} sm onClick=${onCheck ? () => onCheck(line) : undefined} disabled=${!onCheck} label=${on ? "Untick" : "Tick"} />`
              : html`<i>${b.type === "number" ? `${n}.` : "•"}</i>`}
            <span>${text}</span></div>${kids}</div>`;
        }
        case "quote":
          return html`<div key=${k} class="quote">${text}</div>`;
        case "callout":
          return html`<div key=${k} class="callout-b">${b.icon && html`<span class="ci">${b.icon}</span>`}<div>${b.text && html`<p>${text}</p>`}${kids}</div></div>`;
        case "code":
          return html`<pre key=${k}><code>${b.text}</code></pre>`;
        case "equation":
          return html`<div key=${k} class="eqb">${b.text}</div>`;
        case "divider":
          return html`<hr key=${k} />`;
        case "toc":
          return html`<div key=${k} class="toc">${heads.length ? heads.map((h, j) => html`<div key=${j} style=${`padding-left:${(h.level - 1) * 14}px`}>${h.text}</div>`) : html`<span class="faint">No headings yet</span>`}</div>`;
        case "table":
          return html`<${TableView} key=${k} b=${b} ctx=${ctx} />`;
        default:
          return isMedia(b.type) ? html`<${MediaCard} key=${k} b=${b} ctx=${ctx} />` : null;
      }
    });
  };
  return html`<div class="md">${view(trees)}</div>`;
}

// ---- editing ----

/** @type {Item[]} */
const TYPES = [
  { t: "p", label: "Text", keys: "text paragraph plain" },
  { t: "h1", label: "Heading 1", hint: "#", keys: "heading title h1 big large" },
  { t: "h2", label: "Heading 2", hint: "##", keys: "heading h2 medium subtitle" },
  { t: "h3", label: "Heading 3", hint: "###", keys: "heading h3 small" },
  { t: "bullet", label: "Bulleted list", hint: "-", keys: "bulleted list unordered ul" },
  { t: "number", label: "Numbered list", hint: "1.", keys: "numbered list ordered ol" },
  { t: "todo", label: "To-do list", hint: "[]", keys: "todo to-do checkbox checklist task" },
  { t: "toggle", label: "Toggle list", hint: ">", keys: "toggle list collapse fold details" },
  { t: "th1", label: "Toggle heading 1", keys: "toggle heading h1 collapse" },
  { t: "th2", label: "Toggle heading 2", keys: "toggle heading h2 collapse" },
  { t: "th3", label: "Toggle heading 3", keys: "toggle heading h3 collapse" },
  { t: "quote", label: "Quote", hint: '"', keys: "quote blockquote citation" },
  { t: "callout", label: "Callout", keys: "callout note info tip warning box" },
  { t: "code", label: "Code", hint: "```", keys: "code snippet pre" },
  { t: "equation", label: "Block equation", hint: "$$", keys: "equation math tex latex formula" },
  { t: "divider", label: "Divider", hint: "---", keys: "divider line rule separator hr" },
  { t: "table", label: "Table", keys: "table grid rows columns" },
  { t: "image", label: "Image", keys: "image picture photo img" },
  { t: "bookmark", label: "Web bookmark", keys: "bookmark link url web" },
  { t: "embed", label: "Embed", keys: "embed iframe" },
  { t: "video", label: "Video", keys: "video movie youtube" },
  { t: "audio", label: "Audio", keys: "audio sound music" },
  { t: "pdf", label: "PDF", keys: "pdf document" },
  { t: "file", label: "File", keys: "file attachment" },
  { t: "toc", label: "Table of contents", keys: "table of contents toc outline" },
];
/** @type {Item[]} */
const INLINE = [{ act: "date", label: "Today's date", keys: "date today now mention" }];
/** First in the handle's menu, where a phone's screen reaches it. @type {Item} */
const SELECT = { act: "select", label: "Select", keys: "select blocks several multiple" };
/** @type {Item[]} */
const ACTIONS = [
  { act: "duplicate", label: "Duplicate", keys: "duplicate copy" },
  { act: "up", label: "Move up", keys: "move up" },
  { act: "down", label: "Move down", keys: "move down" },
  { act: "delete", label: "Delete", keys: "delete remove" },
];

/** Markdown typed at the start of a text block. @type {[RegExp, BlockType, Partial<Block>?][]} */
const SHORTCUTS = [
  [/^# $/, "h1"],
  [/^## $/, "h2"],
  [/^### $/, "h3"],
  [/^[-*+] $/, "bullet"],
  [/^1[.)] $/, "number"],
  [/^(\[ ?\]|- \[ \]) $/, "todo", { checked: false }],
  [/^\[x\] $/i, "todo", { checked: true }],
  [/^> $/, "toggle"],
  [/^" $/, "quote"],
  [/^```$/, "code"],
  [/^---$/, "divider"],
  [/^\$\$$/, "equation"],
];

/** Defaults a block of a type starts with. @param {BlockType} t @returns {Partial<Block>} */
const fresh = (t) =>
  t === "table" ? { rows: [["", ""], ["", ""]], header: true, headerCol: false }
  : t === "callout" ? { icon: "💡" }
  : t === "todo" ? { checked: false }
  : isMedia(t) ? { url: "" }
  : {};

/** Depths as the tree has them (a block too deep or under one that cannot
 * hold it moves up), and never an empty list. @param {Block[]} bs */
function fix(bs) {
  /** @type {Block[]} */
  const out = [];
  /** @param {Tree[]} ts @param {number} d */
  const go = (ts, d) => ts.forEach((t) => (out.push(t.b.depth === d ? t.b : { ...t.b, depth: d }), go(t.children, d + 1)));
  go(toTree(bs), 0);
  return out.length ? out : [block("p")];
}

/** The index after block `i`'s subtree. @param {Block[]} bs @param {number} i */
const subtreeEnd = (bs, i) => {
  let j = i + 1;
  while (j < bs.length && bs[j].depth > bs[i].depth) j++;
  return j;
};

/** @param {HTMLTextAreaElement} el */
const fit = (el) => {
  el.style.height = "auto";
  el.style.height = `${el.scrollHeight}px`;
};

/** @param {Item[]} items @param {string} q */
const filter = (items, q) => {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  return items.filter((it) => words.every((w) => `${it.label} ${it.keys}`.toLowerCase().includes(w)));
};

const PLACEHOLDER = /** @type {Record<string, string>} */ ({
  h1: "Heading 1", h2: "Heading 2", h3: "Heading 3", th1: "Toggle heading 1", th2: "Toggle heading 2", th3: "Toggle heading 3",
  bullet: "List", number: "List", todo: "To-do", toggle: "Toggle", quote: "Quote", callout: "Callout", code: "Code", equation: "TeX, e.g. E = mc^2",
});

/**
 * The block editor. `value` is read once; every change calls `onChange`
 * with the body's Markdown.
 * @param {{ value: string, onChange: (md: string) => void, ctx: Ctx, autoFocus?: boolean, placeholder?: string, id?: string }} p
 */
export function BodyEditor({ value, onChange, ctx, autoFocus, placeholder, id }) {
  const [blocks, setBlocks] = useState(() => fix(parse(value)));
  // The block with the caret shows a text box; the rest show their text formatted.
  const [cur, setCur] = useState(/** @type {number|null} */ (autoFocus ? blocks[0].id : null));
  const [closed, setClosed] = useState(/** @type {Set<number>} */ (new Set()));
  const [menu, setMenu] = useState(/** @type {{ id: number, mode: "slash"|"turn", start: number, q: string, sel: number }|null} */ (null));
  // Where to put the caret after the next render.
  const want = useRef(/** @type {{ id: number, at: number|"end", end?: number, field?: string }|null} */ (autoFocus ? { id: blocks[0].id, at: "end" } : null));
  const root = useRef(/** @type {HTMLDivElement|null} */ (null));
  // Blocks selected whole, by id: the block the selection started from and
  // the one it reaches (what is nested in the lower one comes along).
  const [sel, setSel] = useState(/** @type {{ a: number, h: number }|null} */ (null));
  // A hidden text box holds the selected blocks' Markdown while they are
  // selected, so the keys and the clipboard (⌘C, the Edit menu) reach it.
  const catcher = useRef(/** @type {HTMLTextAreaElement|null} */ (null));
  const grab = useRef(false);
  // A press the selection took (a ⇧-click, a tap that grows it): its focus and click are not the block's.
  const took = useRef(false);

  useLayoutEffect(() => {
    const c = catcher.current;
    if (!sel || !c) return;
    if (grab.current) {
      grab.current = false;
      c.focus({ preventScroll: true });
    }
    if (document.activeElement === c) c.select();
  }, [sel, blocks]);

  useEffect(() => {
    if (!sel) return;
    /** @param {PointerEvent} e */
    const down = (e) => !root.current?.contains(/** @type {Node} */ (e.target)) && setSel(null);
    document.addEventListener("pointerdown", down, true);
    return () => document.removeEventListener("pointerdown", down, true);
  }, [!sel]);

  useLayoutEffect(() => {
    const w = want.current;
    if (!w || !root.current) return;
    want.current = null;
    const el = /** @type {HTMLTextAreaElement|HTMLInputElement|null} */ (root.current.querySelector(`[data-${w.field ?? "b"}="${w.id}"]`));
    if (!el) return;
    el.focus();
    if ("setSelectionRange" in el && el.type !== "checkbox") {
      const at = w.at === "end" ? el.value.length : w.at;
      el.setSelectionRange(at, w.end ?? at);
    }
  });

  /** @param {Block[]} next @param {{ id: number, at: number|"end", end?: number, field?: string }} [focus] */
  const commit = (next, focus) => {
    const fixed = fix(next);
    setBlocks(fixed);
    onChange(serialize(fixed));
    if (focus) {
      want.current = focus;
      setCur(focus.id);
    }
  };
  /** @param {number} i @param {Partial<Block>} patch @param {{ id: number, at: number|"end", end?: number, field?: string }} [focus] */
  const update = (i, patch, focus) => commit(blocks.map((b, j) => (j === i ? { ...b, ...patch } : b)), focus);
  /** @param {number} i the index to insert at @param {Block[]} bs */
  const insert = (i, ...bs) => [...blocks.slice(0, i), ...bs, ...blocks.slice(i)];
  /** Focus a block: its text box, or its first field. @param {number} i @param {number|"end"} at */
  const focusAt = (i, at) => {
    const b = blocks[i];
    if (!b) return;
    want.current = { id: b.id, at, field: TEXTUAL.has(b.type) ? "b" : isMedia(b.type) ? "u" : "c" };
    setCur(b.id);
    setMenu(null);
  };

  /** Turns block `i` into type `t`, or adds a block of that type after it
   * when it has text and the slash menu asked. @param {number} i @param {BlockType} t @param {string} text @param {boolean} replace */
  const convert = (i, t, text, replace) => {
    const b = blocks[i];
    const nb = { ...b, ...fresh(t), type: t, text: TEXTUAL.has(t) || isMedia(t) ? text : "" };
    const keep = replace || !text.trim();
    /** @type {Block[]} */
    let next;
    /** @type {Block} */
    let target;
    if (keep && (TEXTUAL.has(t) || !text.trim())) {
      target = nb;
      next = blocks.map((x, j) => (j === i ? nb : x));
      if (!TEXTUAL.has(t) && t !== "table" && !isMedia(t)) {
        // A divider or contents: the caret goes on to a text block after it.
        const after = blocks[i + 1];
        if (after && after.type === "p" && !after.text) target = after;
        else {
          target = block("p", { depth: b.depth });
          next.splice(i + 1, 0, target);
        }
      }
    } else {
      target = block(t, { ...fresh(t), depth: b.depth });
      next = blocks.map((x, j) => (j === i ? { ...x, text } : x));
      next.splice(subtreeEnd(blocks, i), 0, target);
    }
    commit(next, { id: target.id, at: "end", field: TEXTUAL.has(target.type) ? "b" : isMedia(target.type) ? "u" : "c" });
  };

  /** @param {number} i @param {Item} it */
  const choose = (i, it) => {
    const b = blocks[i];
    const m = menu;
    setMenu(null);
    let text = b.text;
    let caret = text.length;
    if (it.act === "select") return pick(i, i);
    if (m?.mode === "slash") {
      text = text.slice(0, m.start) + text.slice(m.start + 1 + m.q.length);
      caret = m.start;
    }
    if (it.act === "date") {
      const tag = `<date start="${ctx.m.today}" />`;
      update(i, { text: text.slice(0, caret) + tag + text.slice(caret) }, { id: b.id, at: caret + tag.length });
    } else if (it.act === "delete") {
      const next = blocks.filter((_, j) => j < i || j >= subtreeEnd(blocks, i));
      const to = next[Math.max(0, i - 1)];
      commit(next, to && TEXTUAL.has(to.type) ? { id: to.id, at: "end" } : undefined);
    } else if (it.act === "duplicate") {
      const end = subtreeEnd(blocks, i);
      const copy = blocks.slice(i, end).map(({ id: _, ...x }) => block(x.type, { ...x, rows: x.rows?.map((r) => [...r]) }));
      commit(insert(end, ...copy));
    } else if (it.act === "up" || it.act === "down") {
      const end = subtreeEnd(blocks, i);
      const mine = blocks.slice(i, end);
      const rest = [...blocks.slice(0, i), ...blocks.slice(end)];
      let at = i;
      if (it.act === "up") {
        while (at > 0 && rest[at - 1].depth > b.depth) at--;
        at = Math.max(0, at - 1);
      } else if (i < rest.length) at = subtreeEnd(rest, i);
      commit([...rest.slice(0, at), ...mine, ...rest.slice(at)]);
    } else if (it.t) convert(i, it.t, text, m?.mode === "turn" || !text.slice(0, caret).trim());
  };

  /** Moves block `i` and what is nested in it by `by` levels. @param {number} i @param {number} by */
  const shift = (i, by) => {
    const end = subtreeEnd(blocks, i);
    commit(blocks.map((b, j) => (j >= i && j < end ? { ...b, depth: Math.max(0, b.depth + by) } : b)), { id: blocks[i].id, at: "end" });
  };
  /** Whether block `i` can nest under the block above it. @param {number} i */
  const canIndent = (i) => {
    const b = blocks[i];
    if (b.depth >= MAX_DEPTH) return false;
    for (let j = i - 1; j >= 0; j--) {
      if (blocks[j].depth < b.depth) return false;
      if (blocks[j].depth === b.depth) return holds(blocks[j].type);
    }
    return false;
  };

  // ---- blocks selected whole ----

  /** The selected blocks as indices [from, to), or null. */
  const range = (() => {
    if (!sel) return null;
    const a = blocks.findIndex((b) => b.id === sel.a);
    const h = blocks.findIndex((b) => b.id === sel.h);
    return a < 0 || h < 0 ? null : /** @type {[number, number]} */ ([Math.min(a, h), subtreeEnd(blocks, Math.max(a, h))]);
  })();
  const picked = range ? blocks.slice(...range) : [];
  const pickedMd = picked.length ? serialize(fix(picked.map((b) => ({ ...b, depth: b.depth - Math.min(...picked.map((x) => x.depth)) })))) : "";

  /** Selects blocks `a` to `h` (indices) whole. @param {number} a @param {number} h */
  const pick = (a, h) => {
    if (!sel) {
      setCur(null);
      setMenu(null);
      want.current = null;
      getSelection()?.removeAllRanges();
      // On a touch screen the keyboard goes; elsewhere the keys go to the selection.
      if (TOUCH) /** @type {HTMLElement|null} */ (document.activeElement)?.blur();
      else grab.current = true;
    }
    setSel({ a: blocks[a].id, h: blocks[h].id });
  };
  /** Ends the selection, the caret going to block `i`. @param {number} i */
  const unpick = (i) => {
    setSel(null);
    focusAt(i, "end");
  };
  const removePicked = () => {
    if (!range) return;
    let next = [...blocks.slice(0, range[0]), ...blocks.slice(range[1])];
    if (!next.length) next = [block("p")];
    const to = next[Math.max(0, range[0] - 1)];
    setSel(null);
    commit(next, !TOUCH && TEXTUAL.has(to.type) ? { id: to.id, at: "end" } : undefined);
  };
  /** @param {number} by */
  const nestPicked = (by) => {
    if (!range || (by > 0 ? !canIndent(range[0]) : !picked.some((b) => b.depth > 0))) return;
    commit(blocks.map((b, j) => (j >= range[0] && j < range[1] ? { ...b, depth: Math.max(0, b.depth + by) } : b)));
  };
  const duplicatePicked = () => {
    if (!range) return;
    const copy = picked.map(({ id: _, ...x }) => block(x.type, { ...x, rows: x.rows?.map((r) => [...r]) }));
    commit(insert(range[1], ...copy));
    setSel({ a: copy[0].id, h: copy[copy.length - 1].id });
  };
  /** The bar's Copy and Cut (the keys go through the hidden text box). @param {boolean} cut */
  const copyPicked = async (cut) => {
    try {
      await navigator.clipboard.writeText(pickedMd);
    } catch {
      catcher.current?.focus({ preventScroll: true });
      catcher.current?.select();
      if (!document.execCommand("copy")) return ctx.toast("Could not copy the blocks", true);
    }
    if (cut) removePicked();
    else ctx.toast(picked.length === 1 ? "Block copied" : `${picked.length} blocks copied`);
  };
  /** @param {string} t */
  const pasteOver = (t) => {
    if (!range) return;
    const d = blocks[range[0]].depth;
    const pasted = t.trim() ? parse(t).map((x) => ({ ...x, depth: x.depth + d })) : [];
    const last = pasted[pasted.length - 1];
    setSel(null);
    commit([...blocks.slice(0, range[0]), ...pasted, ...blocks.slice(range[1])], last && TEXTUAL.has(last.type) ? { id: last.id, at: "end" } : undefined);
  };

  /** Keys while blocks are selected. @param {KeyboardEvent} e */
  const onPickedKey = (e) => {
    if (!range || !sel) return;
    const [lo, hi] = range;
    const a = blocks.findIndex((b) => b.id === sel.a);
    const h = blocks.findIndex((b) => b.id === sel.h);
    /** @param {() => void} f */
    const act = (f) => {
      e.preventDefault();
      e.stopPropagation();
      f();
    };
    if (e.metaKey || e.ctrlKey) {
      if (e.key.toLowerCase() === "a" && !e.shiftKey) act(() => pick(0, blocks.length - 1));
      else if (e.key.toLowerCase() === "d" && !e.shiftKey) act(duplicatePicked);
      // ⌘C, ⌘X and ⌘V reach the clipboard events; ⌘↵ saves.
      return;
    }
    if (e.key === "Escape") return act(() => unpick(h));
    if (e.key === "Enter") return act(() => unpick(lo));
    if (e.key === "Backspace" || e.key === "Delete") return act(removePicked);
    if (e.key === "Tab") return act(() => nestPicked(e.shiftKey ? -1 : 1));
    if (e.key === "ArrowUp" || e.key === "ArrowDown") {
      const up = e.key === "ArrowUp";
      // ⇧ moves the end it reached; without, the block above or below is
      // selected instead (or the first or last selected, at the edge).
      if (e.shiftKey) {
        const j = up ? visiblePrev(h) : visibleNext(h >= a ? subtreeEnd(blocks, h) - 1 : h);
        return act(() => j >= 0 && setSel({ a: sel.a, h: blocks[j].id }));
      }
      const j = up ? visiblePrev(lo) : visibleNext(hi - 1);
      const to = blocks[j >= 0 ? j : up ? lo : Math.max(a, h)];
      return act(() => setSel({ a: to.id, h: to.id }));
    }
    if (e.key.length === 1) e.preventDefault();
  };

  /** The block at height `y`, or the nearest one above or below the blocks. @param {number} y */
  const rowAt = (y) => {
    const rows = /** @type {HTMLElement[]} */ ([...(root.current?.querySelectorAll(":scope > .eb") ?? [])]);
    const r = rows.find((el) => el.getBoundingClientRect().bottom > y) ?? rows[rows.length - 1];
    return r ? Number(r.dataset.i) : -1;
  };
  /** @param {PointerEvent} e */
  const onDown = (e) => {
    took.current = false;
    const t = /** @type {HTMLElement} */ (e.target);
    const mouse = e.pointerType === "mouse";
    if (t.closest(".esel, .pop") || (mouse && e.button !== 0)) return;
    const row = /** @type {HTMLElement|null} */ (t.closest(".beditor > .eb"));
    const i = row ? Number(row.dataset.i) : -1;
    const from = blocks.findIndex((b) => b.id === cur);
    if (i >= 0 && (sel ? e.shiftKey || !mouse : e.shiftKey && mouse && from >= 0 && from !== i)) {
      // ⇧-click: from the block with the caret, or the selection's start, to
      // this one. On a touch screen a tap grows the selection.
      e.preventDefault();
      took.current = true;
      if (sel) setSel({ a: sel.a, h: blocks[i].id });
      else pick(from, i);
      return;
    }
    if (sel) setSel(null);
    if (!mouse || i < 0 || e.shiftKey || t.closest("button, input, .tbl")) return;
    // A drag that leaves its block selects blocks whole.
    let on = false;
    /** @param {PointerEvent} ev */
    const move = (ev) => {
      if (!(ev.buttons & 1)) return end();
      const j = rowAt(ev.clientY);
      if (j < 0 || (!on && j === i)) return;
      if (!on) pick(i, j);
      else setSel((s) => (s && s.h !== blocks[j].id ? { a: s.a, h: blocks[j].id } : s));
      on = true;
    };
    const end = () => {
      document.removeEventListener("pointermove", move);
      document.removeEventListener("pointerup", end);
    };
    document.addEventListener("pointermove", move);
    document.addEventListener("pointerup", end);
  };
  /** The focus and click of a press the selection took. @param {Event} e */
  const swallow = (e) => {
    if (!took.current) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.type === "click") took.current = false;
  };

  /** @param {Block} b @param {number} i */
  const items = (b, i) => {
    if (!menu || menu.id !== b.id) return [];
    if (menu.mode === "turn") return filter([SELECT, ...TYPES.filter((x) => TEXTUAL.has(/** @type {BlockType} */ (x.t)) || !TEXTUAL.has(b.type)), ...ACTIONS].filter((x) => !(x.act === "up" && i === 0)), menu.q);
    return filter([...TYPES, ...INLINE], menu.q);
  };

  /** @param {KeyboardEvent} e @param {Block} b @param {number} i */
  const onKey = (e, b, i) => {
    const el = /** @type {HTMLTextAreaElement} */ (e.currentTarget);
    const s = el.selectionStart;
    const en = el.selectionEnd;
    const text = el.value;
    const mod = e.metaKey || e.ctrlKey;
    const k = e.key.toLowerCase();
    const list = items(b, i);
    if (menu?.id === b.id && list.length) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        setMenu({ ...menu, sel: (menu.sel + (e.key === "ArrowDown" ? 1 : list.length - 1)) % list.length });
        return;
      }
      if ((e.key === "Enter" || e.key === "Tab") && !e.isComposing) {
        e.preventDefault();
        choose(i, list[Math.min(menu.sel, list.length - 1)]);
        return;
      }
    }
    if (e.key === "Escape" && menu) {
      e.preventDefault();
      e.stopPropagation();
      setMenu(null);
      return;
    }
    if (e.shiftKey && !mod && !e.altKey && (e.key === "ArrowUp" ? s === 0 && (en === 0 || en === text.length || el.selectionDirection === "backward")
      : e.key === "ArrowDown" && en === text.length && (s === en || s === 0 || el.selectionDirection === "forward"))) {
      // ⇧↑ or ⇧↓ at the block's edge selects it whole, and then the blocks beyond.
      e.preventDefault();
      pick(i, i);
      return;
    }
    if (mod && k === "a" && !e.shiftKey && s === 0 && en === text.length && blocks.length > 1) {
      // ⌘A with the block's text already selected: every block.
      e.preventDefault();
      pick(0, blocks.length - 1);
      return;
    }
    /** @param {string} open @param {string} close */
    const wrap = (open, close) => {
      e.preventDefault();
      e.stopPropagation();
      update(i, { text: text.slice(0, s) + open + text.slice(s, en) + close + text.slice(en) }, { id: b.id, at: s + open.length, end: en + open.length });
    };
    if (mod && !e.altKey && b.type !== "code" && b.type !== "equation") {
      if (k === "b" && !e.shiftKey) return wrap("**", "**");
      if (k === "i" && !e.shiftKey) return wrap("*", "*");
      if (k === "u" && !e.shiftKey) return wrap("<u>", "</u>");
      if (k === "e" && !e.shiftKey) return wrap("`", "`");
      if ((k === "s" || k === "x") && e.shiftKey) return wrap("~~", "~~");
      if (k === "k" && s !== en) {
        const link = `[${text.slice(s, en)}](https://)`;
        e.preventDefault();
        e.stopPropagation();
        update(i, { text: text.slice(0, s) + link + text.slice(en) }, { id: b.id, at: s + link.length - 9, end: s + link.length - 1 });
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey && !mod && !e.isComposing) {
      if (b.type === "code") {
        if (s === text.length && text.endsWith("\n\n")) {
          e.preventDefault();
          const p = block("p", { depth: b.depth });
          commit(insert(i + 1, p).map((x) => (x.id === b.id ? { ...x, text: text.replace(/\n+$/, "") } : x)), { id: p.id, at: 0 });
        }
        return;
      }
      e.preventDefault();
      const before = text.slice(0, s);
      const after = text.slice(en);
      if ((isList(b.type) || b.type === "quote" || b.type === "callout" || b.type === "toggle") && !text.trim()) {
        if (b.depth > 0) shift(i, -1);
        else update(i, { type: "p" }, { id: b.id, at: 0 });
        return;
      }
      const toggle = b.type === "toggle" || /^th/.test(b.type);
      const type = isList(b.type) ? b.type : "p";
      if (s === 0 && text && !toggle) {
        // At the start: an empty block above, the caret stays.
        commit(insert(i, block(type, { depth: b.depth, ...fresh(type) })), { id: b.id, at: 0 });
        return;
      }
      const nb = block(type, { depth: toggle ? Math.min(b.depth + 1, MAX_DEPTH) : b.depth, text: after, ...fresh(type) });
      const at = toggle ? i + 1 : subtreeEnd(blocks, i);
      if (toggle && closed.has(b.id)) setClosed(new Set([...closed].filter((x) => x !== b.id)));
      const next = blocks.map((x, j) => (j === i ? { ...x, text: before } : x));
      next.splice(at, 0, nb);
      commit(next, { id: nb.id, at: 0 });
      return;
    }
    if (e.key === "Backspace" && s === 0 && en === 0 && !mod) {
      if (b.type !== "p" && (text === "" || (b.type !== "code" && b.type !== "equation"))) {
        e.preventDefault();
        update(i, { type: "p", checked: undefined }, { id: b.id, at: 0 });
      } else if (b.depth > 0) {
        e.preventDefault();
        shift(i, -1);
      } else if (i > 0) {
        e.preventDefault();
        const prev = blocks[i - 1];
        if (TEXTUAL.has(prev.type) && prev.type !== "code" && prev.type !== "equation") {
          commit(blocks.filter((_, j) => j !== i).map((x) => (x.id === prev.id ? { ...x, text: prev.text + text } : x)), { id: prev.id, at: prev.text.length });
        } else if (!TEXTUAL.has(prev.type)) commit(blocks.filter((_, j) => j !== i - 1), { id: b.id, at: 0 });
        else if (!text) commit(blocks.filter((_, j) => j !== i), { id: prev.id, at: "end" });
      }
      return;
    }
    if (e.key === "Delete" && s === en && s === text.length && !mod) {
      const next = blocks[i + 1];
      if (next && TEXTUAL.has(next.type) && next.type !== "code" && b.type !== "code") {
        e.preventDefault();
        commit(blocks.filter((_, j) => j !== i + 1).map((x) => (x.id === b.id ? { ...x, text: text + next.text } : x)), { id: b.id, at: text.length });
      }
      return;
    }
    if (e.key === "Tab" && !mod && !e.altKey) {
      if (e.shiftKey ? b.depth > 0 : canIndent(i)) {
        e.preventDefault();
        shift(i, e.shiftKey ? -1 : 1);
      }
      return;
    }
    if ((e.key === "ArrowUp" || e.key === "ArrowLeft") && !e.shiftKey && !mod && s === en && (e.key === "ArrowUp" ? !text.slice(0, s).includes("\n") : s === 0)) {
      const j = visiblePrev(i);
      if (j >= 0) {
        e.preventDefault();
        focusAt(j, "end");
      }
      return;
    }
    if ((e.key === "ArrowDown" || e.key === "ArrowRight") && !e.shiftKey && !mod && s === en && (e.key === "ArrowDown" ? !text.slice(en).includes("\n") : s === text.length)) {
      const j = visibleNext(i);
      if (j >= 0) {
        e.preventDefault();
        focusAt(j, e.key === "ArrowDown" ? "end" : 0);
      }
    }
  };

  /** @param {Event} e @param {Block} b @param {number} i */
  const onInput = (e, b, i) => {
    const el = /** @type {HTMLTextAreaElement} */ (e.currentTarget);
    fit(el);
    const text = el.value;
    const caret = el.selectionStart;
    if (b.type === "p") {
      for (const [re, t, extra] of SHORTCUTS) {
        if (re.test(text.slice(0, caret))) {
          const rest = text.slice(caret);
          if (t === "divider") convert(i, t, "", true);
          else update(i, { ...fresh(t), ...extra, type: t, text: rest }, { id: b.id, at: 0 });
          setMenu(null);
          return;
        }
      }
    }
    const blocksNext = blocks.map((x, j) => (j === i ? { ...x, text } : x));
    setBlocks(blocksNext);
    onChange(serialize(blocksNext));
    const m = b.type === "code" || b.type === "equation" ? null : text.slice(0, caret).match(/(?:^|\s)\/([^\s/]{0,24}(?: [^\s/]{0,12})?)$/);
    if (m) setMenu({ id: b.id, mode: "slash", start: caret - m[1].length - 1, q: m[1], sel: menu?.id === b.id && menu.q === m[1] ? menu.sel : 0 });
    else if (menu) setMenu(null);
  };

  /** @param {ClipboardEvent} e @param {Block} b @param {number} i */
  const onPaste = (e, b, i) => {
    const t = e.clipboardData?.getData("text/plain") ?? "";
    if (!t.includes("\n") || b.type === "code" || b.type === "equation") return;
    const pasted = parse(t);
    if (pasted.length < 2) return;
    e.preventDefault();
    const el = /** @type {HTMLTextAreaElement} */ (e.currentTarget);
    const before = b.text.slice(0, el.selectionStart);
    const after = b.text.slice(el.selectionEnd);
    const added = pasted.map((x) => ({ ...x, depth: x.depth + b.depth }));
    if (after.trim()) added.push(block("p", { depth: b.depth, text: after }));
    const last = added[after.trim() ? added.length - 2 : added.length - 1];
    const head = before.trim() ? [{ ...b, text: before }] : [];
    commit([...blocks.slice(0, i), ...head, ...added, ...blocks.slice(i + 1)], TEXTUAL.has(last.type) ? { id: last.id, at: "end" } : undefined);
  };

  // What a closed toggle hides.
  /** @type {Set<number>} */
  const hidden = new Set();
  for (let i = 0, hide = -1; i < blocks.length; i++) {
    const b = blocks[i];
    if (hide >= 0 && b.depth > hide) hidden.add(i);
    else hide = closed.has(b.id) && (b.type === "toggle" || /^th/.test(b.type)) ? b.depth : -1;
  }
  /** @param {number} i */
  const visiblePrev = (i) => {
    for (let j = i - 1; j >= 0; j--) if (!hidden.has(j)) return j;
    return -1;
  };
  /** @param {number} i */
  const visibleNext = (i) => {
    for (let j = i + 1; j < blocks.length; j++) if (!hidden.has(j)) return j;
    return -1;
  };

  /** @type {number[]} */
  const numbers = [];
  const empty = blocks.length === 1 && blocks[0].type === "p" && !blocks[0].text;

  /** @param {Block} b @param {number} i */
  const row = (b, i) => {
    numbers.length = b.depth + 1;
    numbers[b.depth] = b.type === "number" ? (numbers[b.depth] ?? 0) + 1 : 0;
    if (hidden.has(i)) return null;
    const list = items(b, i);
    const editing = cur === b.id || b.type === "code" || b.type === "equation";
    const toggle = b.type === "toggle" || /^th/.test(b.type);
    /** @param {Partial<Block>} patch */
    const set = (patch) => update(i, patch);
    const marker =
      b.type === "bullet" ? html`<i class="em">•</i>`
      : b.type === "number" ? html`<i class="em num">${numbers[b.depth]}.</i>`
      : b.type === "todo" ? html`<span class="em"><${StatusBox} s=${b.checked ? "done" : "todo"} sm label=${b.checked ? "Untick" : "Tick"} onClick=${() => set({ checked: !b.checked })} /></span>`
      : toggle ? html`<button class=${`em tgl${closed.has(b.id) ? "" : " open"}`} aria-label=${closed.has(b.id) ? "Open" : "Close"} onClick=${() => {
          const c = new Set(closed);
          c.has(b.id) ? c.delete(b.id) : c.add(b.id);
          setClosed(c);
        }}>${ICON.right}</button>`
      : b.type === "callout" ? html`<input class="em icon" value=${b.icon ?? ""} aria-label="Icon" maxlength="4" placeholder="•" onInput=${(/** @type {any} */ e) => set({ icon: e.currentTarget.value.trim() || undefined })} />`
      : null;
    let body;
    if (TEXTUAL.has(b.type)) {
      const ph = empty && i === 0 ? placeholder ?? "" : cur === b.id ? (b.type === "p" ? "Type / for blocks" : PLACEHOLDER[b.type] ?? "") : (PLACEHOLDER[b.type] ?? "");
      body = editing
        ? html`<textarea class="et" rows="1" data-b=${b.id} value=${b.text} placeholder=${ph} spellcheck=${b.type !== "code" && b.type !== "equation"}
            ref=${(/** @type {HTMLTextAreaElement|null} */ el) => el && fit(el)}
            onFocus=${() => !took.current && cur !== b.id && setCur(b.id)}
            onBlur=${() => menu?.id === b.id && setTimeout(() => setMenu((m) => (m?.id === b.id ? null : m)), 120)}
            onInput=${(/** @type {Event} */ e) => onInput(e, b, i)}
            onKeyDown=${(/** @type {KeyboardEvent} */ e) => onKey(e, b, i)}
            onPaste=${(/** @type {ClipboardEvent} */ e) => onPaste(e, b, i)}></textarea>`
        : html`<div class="et ep" tabindex="0" data-p=${b.id} onFocus=${() => !took.current && focusAt(i, "end")}>${b.text ? inline(b.text, null) : html`<span class="ph">${ph}</span>`}</div>`;
      if (b.type === "code") {
        body = html`<div class="ecode">${body}<input class="elang" value=${b.lang ?? ""} placeholder="Language" aria-label="Code language" onInput=${(/** @type {any} */ e) => set({ lang: e.currentTarget.value.trim() })} /></div>`;
      }
    } else if (isMedia(b.type)) {
      body = html`<div class="emedia"><span class="caps">${/** @type {Record<string, string>} */ (MEDIA_LABEL)[b.type]}</span>
        <input data-u=${b.id} value=${b.url ?? ""} placeholder="https://…" aria-label="URL" onInput=${(/** @type {any} */ e) => set({ url: e.currentTarget.value.trim() })} />
        <input value=${b.text} placeholder="Caption" aria-label="Caption" onInput=${(/** @type {any} */ e) => set({ text: e.currentTarget.value })} /></div>`;
    } else if (b.type === "table") {
      const rows = b.rows ?? [[""]];
      /** @param {string[][]} r */
      const setRows = (r) => set({ rows: r });
      body = html`<div class="etable"><div class="tbl"><table>${rows.map((r, ri) => html`<tr key=${ri}>${r.map((c, ci) => html`<td key=${ci} class=${(b.header && ri === 0) || (b.headerCol && ci === 0) ? "th" : ""}>
          <input value=${c} data-c=${ri === 0 && ci === 0 ? b.id : undefined} aria-label=${`Row ${ri + 1}, column ${ci + 1}`}
            onInput=${(/** @type {any} */ e) => setRows(rows.map((x, xi) => (xi === ri ? x.map((y, yi) => (yi === ci ? e.currentTarget.value : y)) : x)))} /></td>`)}</tr>`)}</table></div>
        <div class="etools">
          <label><input type="checkbox" checked=${!!b.header} onChange=${() => set({ header: !b.header })} /> Header row</label>
          <label><input type="checkbox" checked=${!!b.headerCol} onChange=${() => set({ headerCol: !b.headerCol })} /> Header column</label>
          <button class="mini" onClick=${() => setRows([...rows, rows[0].map(() => "")])}>+ Row</button>
          <button class="mini" onClick=${() => setRows(rows.map((r) => [...r, ""]))}>+ Column</button>
          ${rows.length > 1 && html`<button class="mini" onClick=${() => setRows(rows.slice(0, -1))}>− Row</button>`}
          ${rows[0].length > 1 && html`<button class="mini" onClick=${() => setRows(rows.map((r) => r.slice(0, -1)))}>− Column</button>`}
        </div></div>`;
    } else if (b.type === "divider") body = html`<hr class="ehr" />`;
    else body = html`<div class="etoc caps">Table of contents</div>`;
    const on = range && i >= range[0] && i < range[1];
    return html`<div key=${b.id} class=${`eb t-${b.type}${b.checked ? " on" : ""}${on ? " bs" : ""}`} style=${`--d:${b.depth}`} data-i=${i}>
      <button class="eh" aria-label="Turn into, move or delete" title="Turn into, move or delete" tabindex="-1"
        onClick=${() => setMenu(menu?.id === b.id && menu.mode === "turn" ? null : { id: b.id, mode: "turn", start: 0, q: "", sel: 0 })}>${ICON.dots}</button>
      ${marker}<div class="ebody">${body}</div>
      ${list.length > 0 && html`<div class="pop emenu" role="listbox" onMouseDown=${(/** @type {Event} */ e) => e.preventDefault()}
        ref=${(/** @type {HTMLElement|null} */ el) => el?.scrollIntoView({ block: "nearest" })}>
        ${menu?.mode === "slash" && html`<span class="caps">${menu.q ? "Blocks" : "Type to filter"}</span>`}
        ${list.map((it, k) => html`<button key=${it.label} role="option" aria-selected=${k === menu?.sel} class=${`mi${k === menu?.sel ? " cur" : ""}${it.act === "delete" ? " bad" : ""}`}
          onClick=${() => choose(i, it)}><span class="l">${it.label}</span>${it.hint && html`<em>${it.hint}</em>`}</button>`)}
      </div>`}
    </div>`;
  };

  return html`<div class=${`beditor${range ? " picking" : ""}`} id=${id} ref=${root}
      onPointerDown=${onDown} onMouseDownCapture=${swallow} onClickCapture=${swallow}>
    ${blocks.map(row)}
    <div class="eend" onClick=${() => {
      const last = blocks[blocks.length - 1];
      if (last.type === "p" && !last.text) focusAt(blocks.length - 1, 0);
      else {
        const p = block("p");
        commit([...blocks, p], { id: p.id, at: 0 });
      }
    }}></div>
    ${range && html`<textarea class="ecatch" ref=${catcher} tabindex="-1" inputmode="none" aria-label="Selected blocks" value=${pickedMd}
      onKeyDown=${onPickedKey}
      onBeforeInput=${(/** @type {Event} */ e) => e.preventDefault()}
      onCopy=${(/** @type {ClipboardEvent} */ e) => (e.preventDefault(), e.clipboardData?.setData("text/plain", pickedMd))}
      onCut=${(/** @type {ClipboardEvent} */ e) => (e.preventDefault(), e.clipboardData?.setData("text/plain", pickedMd), removePicked())}
      onPaste=${(/** @type {ClipboardEvent} */ e) => (e.preventDefault(), pasteOver(e.clipboardData?.getData("text/plain") ?? ""))}></textarea>`}
    ${range && html`<div class="esel" role="toolbar" aria-label="Selected blocks" onMouseDown=${(/** @type {Event} */ e) => e.preventDefault()}>
      <span class="n">${picked.length === 1 ? "1 block" : `${picked.length} blocks`}</span>
      <button class="mini" onClick=${() => copyPicked(false)}>Copy</button>
      <button class="mini" onClick=${() => copyPicked(true)}>Cut</button>
      <button class="mini" onClick=${duplicatePicked}>Duplicate</button>
      <button class="mini" disabled=${!canIndent(range[0])} onClick=${() => nestPicked(1)}>Indent</button>
      <button class="mini" disabled=${!picked.some((b) => b.depth > 0)} onClick=${() => nestPicked(-1)}>Outdent</button>
      <button class="mini bad" onClick=${removePicked}>Delete</button>
      <span class="grow"></span>
      <button class="mini" onClick=${() => setSel(null)}>Done</button>
    </div>`}
  </div>`;
}
