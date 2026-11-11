// @ts-check
// The page body's Markdown as blocks: the dialect of
// connectors/notion/src/body.rs (ADR 0017, 0021), read into a flat list
// of blocks with a depth (what the editor edits) and written back. A
// block's text stays inline Markdown; inlineRuns() reads it for display.

/**
 * @typedef {"p"|"h1"|"h2"|"h3"|"th1"|"th2"|"th3"|"bullet"|"number"|"todo"|"toggle"|"quote"|"callout"|"code"|"equation"|"divider"|"toc"|"image"|"video"|"audio"|"pdf"|"file"|"bookmark"|"embed"|"table"} BlockType
 * @typedef {{ id: number, type: BlockType, text: string, depth: number, checked?: boolean, lang?: string, icon?: string, url?: string, rows?: string[][], header?: boolean, headerCol?: boolean, line?: number }} Block
 * @typedef {{ b: Block, children: Tree[] }} Tree
 * @typedef {{ text: string, b?: boolean, i?: boolean, s?: boolean, u?: boolean, code?: boolean, eq?: boolean, color?: string, link?: string, mention?: { kind: "page"|"database"|"user"|"date", id?: string, start?: string, end?: string } }} InlineRun
 */

let seq = 0;
/** @param {BlockType} type @param {Partial<Block>} [rest] @returns {Block} */
export const block = (type, rest = {}) => ({ id: ++seq, type, text: "", depth: 0, ...rest });

export const MEDIA = /** @type {const} */ (["image", "video", "audio", "pdf", "file", "bookmark", "embed"]);
const LISTS = new Set(["bullet", "number", "todo"]);
const HOLDS = new Set(["bullet", "number", "todo", "toggle", "th1", "th2", "th3", "callout"]);
/** Types edited as text. */
export const TEXTUAL = new Set(["p", "h1", "h2", "h3", "th1", "th2", "th3", "bullet", "number", "todo", "toggle", "quote", "callout", "code", "equation"]);
/** Levels of nesting the hub keeps (depth 0 is the page's own blocks). */
export const MAX_DEPTH = 2;
const BLOCK_TAGS = ["toggle", "callout", "table", "table-of-contents", ...MEDIA];

/** @param {BlockType} t */
export const holds = (t) => HOLDS.has(t);
/** @param {BlockType} t */
export const isList = (t) => LISTS.has(t);
/** @param {BlockType} t */
export const isMedia = (t) => /** @type {readonly string[]} */ (MEDIA).includes(t);

// ---- reading ----

/** @param {string} t */
const isDivider = (t) => {
  const s = t.replace(/\s/g, "");
  return s.length >= 3 && /^(-+|\*+|_+)$/.test(s);
};
/** @param {string} t */
const fenceOf = (t) => {
  const m = t.match(/^(`{3,}|~{3,})(.*)$/);
  return m ? { c: m[1][0], n: m[1].length, info: m[2].trim() } : null;
};
/** @param {string} t @param {{ c: string, n: number }} f */
const closesFence = (t, f) => t.length >= f.n && [...t].every((x) => x === f.c);
/** @param {string} t */
const isBlockTag = (t) => {
  const m = t.match(/^<\/?([a-z][a-z0-9-]*)/i);
  return !!m && BLOCK_TAGS.includes(m[1]);
};
/** @param {string} t */
const listMarker = (t) => {
  let m = t.match(/^[-*+](?: (.*)|$)/);
  if (m) {
    const rest = m[1] ?? "";
    const td = rest.match(/^\[( |x|X)\](?: (.*)|$)/);
    if (td) return { type: /** @type {BlockType} */ ("todo"), width: 2, text: td[2] ?? "", checked: td[1] !== " " };
    return { type: /** @type {BlockType} */ ("bullet"), width: 2, text: rest, checked: false };
  }
  m = t.match(/^(\d{1,9})[.)](?: (.*)|$)/);
  if (m) return { type: /** @type {BlockType} */ ("number"), width: m[1].length + 2, text: m[2] ?? "", checked: false };
  return null;
};
/** @param {string} attrs @param {string} key */
const attr = (attrs, key) => {
  const m = attrs.match(new RegExp(` ${key}="([^"]*)"`));
  return m ? m[1].replace(/%22/g, '"') : null;
};
/** @param {string} t */
const openTag = (t) => {
  const m = t.match(/^<([a-z][a-z0-9-]*)((?: [^<>]*)?)>$/i);
  return m && !m[2].endsWith("/") ? { name: m[1], attrs: m[2] } : null;
};
/** @param {string} t @returns {Partial<Block>|null} */
const containerOpen = (t) => {
  const o = openTag(t);
  if (!o) return null;
  if (o.name === "toggle") {
    const h = attr(o.attrs, "heading");
    if (!h) return { type: "toggle" };
    const l = Number(h.replace(/^h/, ""));
    return l >= 1 && l <= 6 ? { type: /** @type {BlockType} */ (`th${Math.min(l, 3)}`) } : null;
  }
  if (o.name === "callout") return { type: "callout", icon: attr(o.attrs, "icon") || undefined };
  return null;
};
/** @param {string} t @returns {Partial<Block>|null} */
const mediaLine = (t) => {
  let m = t.match(/^!\[((?:\\.|[^\]\\])*)\]\(([^)\s]+)\)$/);
  if (m) return { type: "image", text: m[1], url: m[2].replace(/%29/g, ")").replace(/%20/g, " ") };
  m = t.match(/^<([a-z]+)((?: [^>]*?)?)(?:\/>|>(.*)<\/\1>)$/);
  if (!m || !isMedia(/** @type {BlockType} */ (m[1]))) return null;
  const url = attr(m[2], "source") ?? attr(m[2], "url");
  return url == null ? null : { type: /** @type {BlockType} */ (m[1]), url, text: m[3] ?? "" };
};
/** @param {string} t */
const isPipeSep = (t) => t.startsWith("|") && t.includes("-") && /^[|\-: ]+$/.test(t);
/**
 * Inline Markdown in pieces: an escape (`\x`), a whole code span, or one
 * other character, so a splitter never looks inside the first two.
 * @param {string} s @returns {Generator<{ at: number, text: string, kind: "esc"|"code"|"char" }>}
 */
function* pieces(s) {
  for (let i = 0; i < s.length; ) {
    if (s[i] === "\\" && i + 1 < s.length) {
      yield { at: i, text: s.slice(i, i + 2), kind: "esc" };
      i += 2;
      continue;
    }
    if (s[i] === "`") {
      const n = (s.slice(i).match(/^`+/) ?? [""])[0].length;
      const close = s.slice(i + n).search(new RegExp(`(?<!\`)\`{${n}}(?!\`)`));
      const len = close >= 0 ? n + close + n : n;
      yield { at: i, text: s.slice(i, i + len), kind: close >= 0 ? "code" : "char" };
      i += len;
      continue;
    }
    yield { at: i, text: s[i], kind: "char" };
    i++;
  }
}
/** A pipe row's cells, `\|` read as `|`. @param {string} t */
const pipeCells = (t) => {
  const s = t.trim().replace(/^\|/, "");
  /** @type {string[]} */
  const cells = [];
  let cur = "";
  for (const p of pieces(s)) {
    if (p.kind === "char" && p.text === "|") cells.push(cur.trim()), (cur = "");
    else cur += p.kind === "esc" && p.text === "\\|" ? "|" : p.text;
  }
  if (cur.trim()) cells.push(cur.trim());
  return cells;
};
/** A `<tr>` line's cells. @param {string} t */
const htmlCells = (t) => {
  const m = t.match(/^<tr>(.*)<\/tr>$/);
  if (!m) return null;
  let rest = m[1].trim();
  const cells = [];
  while (rest) {
    const open = rest.match(/^<t([dh])>/);
    if (!open) return null;
    rest = rest.slice(4);
    const close = `</t${open[1]}>`;
    let end = -1;
    for (const p of pieces(rest)) {
      if (p.kind === "char" && rest.startsWith(close, p.at)) {
        end = p.at;
        break;
      }
    }
    if (end < 0) return null;
    cells.push(rest.slice(0, end).trim());
    rest = rest.slice(end + close.length).trimStart();
  }
  return cells;
};
/** @param {string} t */
const heading = (t) => {
  const m = t.match(/^(#{1,6})(?: (.*)|$)/);
  return m ? { level: Math.min(m[1].length, 3), text: (m[2] ?? "").trim() } : null;
};
/** @param {string} t */
const startsBlock = (t) =>
  !!fenceOf(t) || isDivider(t) || !!heading(t) || /^[>|]/.test(t) || t === "$$" || isBlockTag(t) || !!mediaLine(t) || !!listMarker(t);

/** A line as [render] writes it: a start that would begin a block is escaped. @param {string} line */
export function escapeLineStart(line) {
  if (/^[#>\-+|]/.test(line) || line.startsWith("$$") || isDivider(line) || isBlockTag(line)) return `\\${line}`;
  const m = line.match(/^(\d+)([.)].*)$/);
  return m ? `${m[1]}\\${m[2]}` : line;
}
/** The inverse of escapeLineStart. @param {string} line */
function unescapeLineStart(line) {
  if (line.startsWith("\\") && escapeLineStart(line.slice(1)) === line) return line.slice(1);
  const m = line.match(/^(\d+)\\([.)].*)$/);
  return m && escapeLineStart(m[1] + m[2]) === line ? m[1] + m[2] : line;
}

/** @param {string} line */
const indentOf = (line) => line.length - line.trimStart().length;
/** @param {string} line @param {number} n */
const dedent = (line, n) => line.slice(Math.min(n, indentOf(line)));

/** @param {string[]} lines @param {number} start @param {number} indent @param {boolean} table */
function innerLines(lines, start, indent, table) {
  let depth = 1;
  /** @type {{ c: string, n: number }|null} */
  let fence = null;
  const inner = [];
  let i = start + 1;
  for (; i < lines.length; i++) {
    const t = lines[i].trim();
    if (fence) {
      if (closesFence(t, fence)) fence = null;
    } else if (fenceOf(t)) fence = fenceOf(t);
    else if (table) {
      if (t === "</table>") return { inner, next: i + 1 };
    } else if (containerOpen(t)) depth++;
    else if (t === "</toggle>" || t === "</callout>") {
      if (--depth === 0) return { inner, next: i + 1 };
    }
    inner.push(dedent(lines[i], indent));
  }
  return { inner, next: i };
}

/** @param {string[][]} rows */
const padRows = (rows) => {
  const w = Math.max(1, ...rows.map((r) => r.length));
  return rows.map((r) => [...r, ...Array(w - r.length).fill("")]);
};

/** @param {string[]} lines @param {number} base the first line's number in the source @returns {Tree[]} */
function parseLines(lines, base) {
  /** @type {Tree[]} */
  const out = [];
  /** @param {Block} b @param {Tree[]} [children] */
  const push = (b, children = []) => out.push({ b, children });
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const t = line.trim();
    const indent = indentOf(line);
    const at = base + i;
    if (!t) {
      i++;
      continue;
    }
    const f = fenceOf(t);
    if (f) {
      const code = [];
      for (i++; i < lines.length; i++) {
        if (closesFence(lines[i].trim(), f)) {
          i++;
          break;
        }
        code.push(dedent(lines[i], indent));
      }
      push(block("code", { text: code.join("\n"), lang: f.info }));
      continue;
    }
    if (t === "$$") {
      const expr = [];
      for (i++; i < lines.length; i++) {
        if (lines[i].trim() === "$$") {
          i++;
          break;
        }
        expr.push(dedent(lines[i], indent));
      }
      push(block("equation", { text: expr.join("\n").trim() }));
      continue;
    }
    if (isDivider(t)) {
      push(block("divider"));
      i++;
      continue;
    }
    if (t === "<table-of-contents />" || t === "<table-of-contents/>") {
      push(block("toc"));
      i++;
      continue;
    }
    const open = containerOpen(t);
    if (open) {
      const { inner, next } = innerLines(lines, i, indent, false);
      let end = inner.findIndex((l) => !l.trim());
      if (end < 0) end = inner.length;
      const text = inner.slice(0, end).map((l) => unescapeLineStart(l.trim())).join("\n");
      push(block(/** @type {BlockType} */ (open.type), { ...open, text }), parseLines(inner.slice(end), base + i + 1 + end));
      i = next;
      continue;
    }
    const ot = openTag(t);
    if (ot?.name === "table") {
      const { inner, next } = innerLines(lines, i, indent, true);
      const rows = /** @type {string[][]} */ (inner.map((l) => htmlCells(l.trim())).filter(Boolean));
      push(block("table", { rows: padRows(rows), header: attr(ot.attrs, "header-row") === "true", headerCol: attr(ot.attrs, "header-column") === "true" }));
      i = next;
      continue;
    }
    if (t.startsWith("|") && isPipeSep((lines[i + 1] ?? "").trim())) {
      const rows = [pipeCells(t)];
      for (i += 2; i < lines.length && lines[i].trim().startsWith("|"); i++) rows.push(pipeCells(lines[i]));
      push(block("table", { rows: padRows(rows), header: true, headerCol: false }));
      continue;
    }
    const media = mediaLine(t);
    if (media) {
      push(block(/** @type {BlockType} */ (media.type), media));
      i++;
      continue;
    }
    const h = heading(t);
    if (h) {
      push(block(/** @type {BlockType} */ (`h${h.level}`), { text: h.text }));
      i++;
      continue;
    }
    if (t.startsWith(">")) {
      const q = [];
      for (; i < lines.length && lines[i].trim().startsWith(">"); i++) q.push(lines[i].trim().slice(1).replace(/^ /, ""));
      push(block("quote", { text: q.join("\n") }));
      continue;
    }
    const lm = listMarker(t);
    if (lm) {
      const itemIndent = indent + lm.width;
      const text = [lm.text];
      /** @type {string[]} */
      const body = [];
      let bodyAt = -1;
      for (i++; i < lines.length; i++) {
        const l = lines[i];
        const lt = l.trim();
        if (!lt) {
          if (bodyAt < 0) bodyAt = i;
          body.push("");
          continue;
        }
        if (indentOf(l) >= indent + 2) {
          const de = dedent(l, itemIndent);
          if (body.length === 0 && !startsBlock(de.trim())) text.push(unescapeLineStart(lt));
          else {
            if (bodyAt < 0) bodyAt = i;
            body.push(de);
          }
          continue;
        }
        if (body.length === 0 && !startsBlock(lt)) {
          text.push(lt);
          continue;
        }
        break;
      }
      push(block(lm.type, { text: text.join("\n"), checked: lm.checked, line: at }), parseLines(body, base + (bodyAt < 0 ? i : bodyAt)));
      continue;
    }
    const para = [unescapeLineStart(t)];
    for (i++; i < lines.length; i++) {
      const lt = lines[i].trim();
      if (!lt || startsBlock(lt)) break;
      para.push(unescapeLineStart(lt));
    }
    push(block("p", { text: para.join("\n") }));
  }
  return out;
}

/** The body as a tree of blocks. @param {string} md @returns {Tree[]} */
export function parseTree(md) {
  const lines = md.replace(/\r\n/g, "\n").split("\n").map((l) => {
    const lead = l.match(/^[ \t]*/)?.[0] ?? "";
    return " ".repeat([...lead].reduce((w, c) => w + (c === "\t" ? 4 : 1), 0)) + l.slice(lead.length);
  });
  return parseLines(lines, 0);
}

/** The body as a flat list of blocks with depths. @param {string} md @returns {Block[]} */
export function parse(md) {
  /** @type {Block[]} */
  const out = [];
  /** @param {Tree[]} ts @param {number} d */
  const go = (ts, d) => ts.forEach((t) => (out.push({ ...t.b, depth: d }), go(t.children, d + 1)));
  go(parseTree(md), 0);
  return out;
}

/** A flat list back into a tree; a block too deep, or under one that
 * cannot hold it, moves up. @param {Block[]} blocks @returns {Tree[]} */
export function toTree(blocks) {
  /** @type {Tree[]} */
  const roots = [];
  /** @type {{ t: Tree, d: number }[]} */
  const stack = [];
  for (const b of blocks) {
    let top = stack[stack.length - 1];
    while (top && (top.d >= b.depth || !holds(top.t.b.type) || stack.length > MAX_DEPTH)) {
      stack.pop();
      top = stack[stack.length - 1];
    }
    /** @type {Tree} */
    const t = { b, children: [] };
    (top ? top.t.children : roots).push(t);
    stack.push({ t, d: b.depth });
  }
  return roots;
}

// ---- writing ----

/** @param {string} s */
const urlText = (s) => s.replace(/ /g, "%20").replace(/\)/g, "%29");
/** @param {string} s */
const attrValue = (s) => s.replace(/"/g, "%22").replace(/\n/g, " ");
/** @param {string} s */
const oneLine = (s) => s.replace(/\s*\n\s*/g, " ").trim();
/** @param {string} s */
const longestRun = (s, c = "`") => Math.max(0, ...(s.match(new RegExp(`\\${c}+`, "g")) ?? []).map((x) => x.length));
/** A pipe table cell: `|` escaped, except in code and escapes. @param {string} s */
const pipeCell = (s) => [...pieces(oneLine(s))].map((p) => (p.kind === "char" && p.text === "|" ? "\\|" : p.text)).join("");
/** A `<table>` cell: a closing cell tag escaped, except in code. @param {string} s */
const htmlCell = (s) => {
  const t = oneLine(s);
  return [...pieces(t)].map((p) => (p.kind === "char" && p.text === "<" && /^<\/t[dh]>/.test(t.slice(p.at)) ? "\\<" : p.text)).join("");
};

/** @param {Tree[]} trees @returns {string[]} */
function lines(trees) {
  /** @type {string[]} */
  const out = [];
  let number = 0;
  /** @type {Block|null} */
  let prev = null;
  for (const { b, children } of trees) {
    number = b.type === "number" ? number + 1 : 0;
    if (prev && !(isList(prev.type) && isList(b.type))) out.push("");
    prev = b;
    const text = b.text.replace(/\r/g, "");
    const textLines = () => text.split("\n").map((l) => l.trim()).filter(Boolean);
    switch (b.type) {
      case "p":
        out.push(...textLines().map(escapeLineStart));
        break;
      case "h1":
      case "h2":
      case "h3":
        out.push(`${"#".repeat(Number(b.type[1]))} ${oneLine(text)}`.trimEnd());
        break;
      case "quote":
        out.push(...(textLines().length ? textLines() : [""]).map((l) => (l ? `> ${l}` : ">")));
        break;
      case "divider":
        out.push("---");
        break;
      case "toc":
        out.push("<table-of-contents />");
        break;
      case "code": {
        const fence = "`".repeat(Math.max(2, longestRun(text)) + 1);
        out.push(`${fence}${b.lang && b.lang !== "plain text" ? b.lang : ""}`);
        if (text) out.push(...text.split("\n"));
        out.push(fence);
        break;
      }
      case "equation":
        out.push("$$");
        if (text.trim()) out.push(...text.trim().split("\n"));
        out.push("$$");
        break;
      case "toggle":
      case "th1":
      case "th2":
      case "th3":
      case "callout": {
        const tag = b.type === "callout" ? "callout" : "toggle";
        out.push(b.type === "callout" ? (b.icon ? `<callout icon="${attrValue(b.icon)}">` : "<callout>") : b.type === "toggle" ? "<toggle>" : `<toggle heading="h${b.type[2]}">`);
        out.push(...textLines().map(escapeLineStart));
        if (children.length) out.push("", ...lines(children));
        out.push(`</${tag}>`);
        break;
      }
      case "table": {
        const rows = padRows(b.rows?.length ? b.rows : [[""]]);
        if (b.header && !b.headerCol) {
          const row = (/** @type {string[]} */ r) => `|${r.map((c) => (pipeCell(c) ? ` ${pipeCell(c)} |` : "  |")).join("")}`;
          out.push(row(rows[0]), `|${" --- |".repeat(rows[0].length)}`, ...rows.slice(1).map(row));
        } else {
          out.push(`<table header-row="${!!b.header}" header-column="${!!b.headerCol}">`);
          out.push(...rows.map((r) => `<tr>${r.map((c) => `<td>${htmlCell(c)}</td>`).join("")}</tr>`));
          out.push("</table>");
        }
        break;
      }
      case "bullet":
      case "number":
      case "todo": {
        const marker = b.type === "number" ? `${number}. ` : b.type === "todo" ? `- [${b.checked ? "x" : " "}] ` : "- ";
        const pad = " ".repeat(b.type === "number" ? marker.length : 2);
        const ls = textLines();
        out.push(`${marker}${ls[0] ?? ""}`.trimEnd(), ...ls.slice(1).map((l) => pad + escapeLineStart(l)));
        if (children.length && !isList(children[0].b.type)) out.push("");
        out.push(...lines(children).map((l) => (l ? pad + l : l)));
        break;
      }
      default:
        if (isMedia(b.type)) {
          const url = (b.url ?? "").trim();
          if (!url) break;
          out.push(b.type === "image" ? `![${oneLine(text)}](${urlText(url)})` : `<${b.type} source="${attrValue(url)}">${oneLine(text)}</${b.type}>`);
        }
    }
  }
  return out;
}

/** Blocks as the body's Markdown, ending in a newline unless empty.
 * Empty paragraphs (Notion's spacing, never written) and media without a
 * URL are left out; every other block is kept, even empty.
 * @param {Block[]} blocks */
export function serialize(blocks) {
  const kept = blocks.filter((b) => !(b.type === "p" && !b.text.trim()) && !(isMedia(b.type) && !(b.url ?? "").trim()));
  const s = lines(toTree(kept)).join("\n").replace(/^\n+|\n+$/g, "");
  return s ? `${s}\n` : "";
}

/** The Markdown as the hub would write it back, to compare two bodies. @param {string} md */
export const normalize = (md) => serialize(parse(md));

// ---- inline ----

const COLORS = ["gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red"];
/** @param {string} c */
const colorOf = (c) => {
  const m = c.match(/^([a-z]+)(_bg|_background)?$/);
  return m && COLORS.includes(m[1]) ? (m[2] ? `${m[1]}_bg` : m[1]) : null;
};
/** @param {string} s @param {string} pat */
const unescapedFind = (s, pat) => {
  for (let i = 0; i < s.length; i++) {
    if (s[i] === "\\") i++;
    else if (s.startsWith(pat, i)) return i;
  }
  return -1;
};

/** Inline Markdown as styled runs, like body.rs's parse_inline.
 * @param {string} text @returns {InlineRun[]} */
export function inlineRuns(text) {
  /** @type {InlineRun[]} */
  const out = [];
  /** @type {Omit<InlineRun, "text">} */
  let st = {};
  /** @param {string} s @param {Omit<InlineRun, "text">} [style] */
  const emit = (s, style = st) => {
    const last = out[out.length - 1];
    // A mention or an equation is a run of its own.
    if (last && !style.mention && !style.eq && JSON.stringify({ ...last, text: "" }) === JSON.stringify({ ...style, text: "" })) last.text += s;
    else out.push({ ...style, text: s });
  };
  /** @type {{ end: number, skip: number }|null} */
  let linkEnd = null;
  /** @param {number} from @param {string} pat */
  const restHas = (from, pat) => unescapedFind(text.slice(from), pat) >= 0;
  let i = 0;
  while (i < text.length) {
    if (linkEnd && i === linkEnd.end) {
      st = { ...st, link: undefined };
      i = linkEnd.skip;
      linkEnd = null;
      continue;
    }
    const c = text[i];
    const rest = text.slice(i);
    let m;
    if (c === "\\" && i + 1 < text.length && /[!-/:-@[-`{-~]/.test(text[i + 1])) {
      emit(text[i + 1]);
      i += 2;
    } else if (c === "<" && (m = rest.match(/^<date ([^>]*?)\s*\/>/))) {
      const a = ` ${m[1]}`;
      const start = attr(a, "start") ?? "";
      const end = attr(a, "end") ?? undefined;
      emit(end ? `${start} → ${end}` : start, { ...st, mention: { kind: "date", start, end } });
      i += m[0].length;
    } else if (c === "<" && (m = rest.match(/^<mention ([^>]*?)\s*(?:\/>|>((?:\\.|(?!<\/mention>).)*)<\/mention>)/))) {
      const a = ` ${m[1]}`;
      const url = attr(a, "url") ?? "";
      const user = url.startsWith("user://");
      const id = user ? url.slice(7) : (url.split(/[?#]/)[0].match(/([0-9a-f]{32})$/i)?.[1] ?? url.replace(/-/g, "").match(/([0-9a-f]{32})$/i)?.[1]);
      if (!id) {
        emit(c);
        i++;
        continue;
      }
      const label = m[2] ? inlineRuns(m[2]).map((r) => r.text).join("") : user ? "@" : "Untitled";
      emit(label, { ...st, mention: { kind: user ? "user" : attr(a, "type") === "database" ? "database" : "page", id } });
      i += m[0].length;
    } else if (rest.startsWith("<u>") && !st.u && restHas(i + 3, "</u>")) {
      st = { ...st, u: true };
      i += 3;
    } else if (rest.startsWith("</u>") && st.u) {
      st = { ...st, u: undefined };
      i += 4;
    } else if (!st.color && (m = rest.match(/^<span color="([a-z_]+)">/)) && colorOf(m[1]) && restHas(i + m[0].length, "</span>")) {
      st = { ...st, color: /** @type {string} */ (colorOf(m[1])) };
      i += m[0].length;
    } else if (rest.startsWith("</span>") && st.color) {
      st = { ...st, color: undefined };
      i += 7;
    } else if (c === "$" && (m = rest.match(/^\$([^\s$](?:\\.|[^$\\])*?)(?<!\s)\$/))) {
      emit(m[1], { ...st, eq: true });
      i += m[0].length;
    } else if (c === "`") {
      const n = (rest.match(/^`+/) ?? [""])[0].length;
      const close = rest.slice(n).search(new RegExp(`(?<!\`)\`{${n}}(?!\`)`));
      if (close >= 0) {
        let code = rest.slice(n, n + close);
        if (code.length >= 2 && code.startsWith(" ") && code.endsWith(" ") && code.trim()) code = code.slice(1, -1);
        emit(code, { ...st, code: true });
        i += n + close + n;
      } else {
        emit(rest.slice(0, n));
        i += n;
      }
    } else if (c === "*") {
      let k = (rest.match(/^\*+/) ?? [""])[0].length;
      i += k;
      if (st.b && st.i && k >= 3) (st = { ...st, b: undefined, i: undefined }), (k -= 3);
      else if (st.b && k >= 2) (st = { ...st, b: undefined }), (k -= 2);
      else if (st.i && k >= 1) (st = { ...st, i: undefined }), (k -= 1);
      if (k >= 2 && !st.b && restHas(i, "**")) (st = { ...st, b: true }), (k -= 2);
      if (k >= 1 && !st.i && restHas(i, "*")) (st = { ...st, i: true }), (k -= 1);
      if (k) emit("*".repeat(k));
    } else if (c === "~" && text[i + 1] === "~") {
      i += 2;
      if (st.s) st = { ...st, s: undefined };
      else if (restHas(i, "~~")) st = { ...st, s: true };
      else emit("~~");
    } else if (c === "[" && !st.link && (m = rest.match(/^\[((?:\\.|`[^`]*`|[^\]\\[])*)\]\(\s*([^)\s]+)\s*\)/))) {
      st = { ...st, link: m[2].replace(/%29/g, ")").replace(/%20/g, " ") };
      linkEnd = { end: i + 1 + m[1].length, skip: i + m[0].length };
      i += 1;
    } else {
      emit(c);
      i++;
    }
  }
  return out.map((r) => /** @type {InlineRun} */ (Object.fromEntries(Object.entries(r).filter(([, v]) => v !== undefined))));
}

/** Text without Markdown, for a preview. @param {string} text */
export const plainText = (text) => inlineRuns(text).map((r) => r.text).join("");
