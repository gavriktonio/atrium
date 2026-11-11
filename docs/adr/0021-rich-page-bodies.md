# 0021: Rich page bodies and a block editor

Status: Accepted (2026-11-11). Amends [0017](0017-rich-tasks.md).

## Context
ADR 0017 made a task's page body readable and writable as a small
Markdown dialect: paragraphs, headings, lists, quotes, code and dividers.
Any other block made the whole body read-only. Notion users reach for
toggles, callouts, tables and colour all the time, so many real bodies
could only be appended to. Text formatting outside the dialect
(underline, colour, mentions) was lost whenever a block was edited.

The app edited a body as raw Markdown in a text box, and the New task
popup had no body at all. The owner asked for:

- writing the body right away in the New task popup;
- an editor that works like Notion's, with `/heading` and the like
  opening a menu of block types;
- as much of Notion's format as can be supported;
- the body on create in the API, CLI and MCP, if it was missing. It was
  already there (`body` on `tasks.create`, `--body` and `--body-file`,
  `create_task.body`).

## Decision

### The dialect grows to Notion-flavored Markdown
The dialect in `connectors/notion/src/body.rs` follows the tags of
Notion's own Markdown (the one its MCP server speaks), so agents already
know it. It still reads back exactly as written, and a body made only of
these blocks is editable:

| Notion | Markdown |
|---|---|
| toggle | `<toggle>`, the title, a blank line, the blocks inside, `</toggle>` |
| toggle heading 1–3 | `<toggle heading="h2">` … `</toggle>` |
| callout (emoji icon or none) | `<callout icon="💡">` … `</callout>` |
| equation | `$$` lines around the TeX |
| table | a pipe table when only the first row is a header; otherwise `<table header-row="false" header-column="true">` with `<tr><td>…</td></tr>` rows |
| table of contents | `<table-of-contents />` |
| image, video, audio, PDF, file by URL | `![caption](url)`, `<video source="url">caption</video>`, likewise `audio`, `pdf`, `file` |
| bookmark, embed | `<bookmark source="url">caption</bookmark>`, `<embed …>` |
| underline, colour | `<u>…</u>`, `<span color="red">…</span>` (`red_bg` for a background) |
| inline equation | `$x^2$` (`$5 and $10` stays text) |
| page, database, person and date mentions | `<mention url="https://www.notion.so/<id>">Page</mention>`, `type="database"`, `<mention url="user://<id>">@Name</mention>`, `<date start="2026-11-11" end="…" />` |

Toggles, toggle headings and callouts hold blocks, like list items, up to
three levels. `<` and `$` in text are escaped only when they would
otherwise read as a tag or an equation, so existing bodies keep their
Markdown and their `version`.

Still read-only: files uploaded to Notion (their URLs expire, so they
cannot be written back), callouts with a custom icon, sub-pages,
databases, columns, synced blocks, link previews and breadcrumbs. A
block's own colour is not in the dialect: an edit in place keeps it, a
new block has none.

### One editor, in the task pane and the New task popup
`apps/edge/ui/app/blocks.js` reads and writes the same dialect as a flat
list of blocks with depths, and `notes.js` holds the reader and the block
editor:

- `/` opens a menu of block types, filtered as you type (`/head`,
  `/todo`, `/table`), with Today's date; the handle beside a block opens
  the same menu to turn it into another type, duplicate, move or delete
  it. Phones use the handle.
- Markdown at the start of a text block turns it into a block, as in
  Notion: `# `, `## `, `### `, `- `, `1. `, `[] `, `> ` (a toggle), `" `
  (a quote), ```` ``` ````, `---`, `$$`.
- Enter splits a block (a list continues it, a toggle starts its first
  child, an empty list item outdents); Backspace at the start turns a
  block back into text, then outdents it, then merges it; Tab and
  Shift-Tab nest. Pasting several lines of Markdown makes blocks.
- A block's text is inline Markdown, shown formatted except in the block
  with the caret. ⌘B, ⌘I, ⌘U, ⌘E, ⌘⇧S and ⌘K wrap the selection.
- The task pane can still edit the Markdown itself ("Edit as Markdown").

The New task popup has the editor under the title; Enter in the title or
⌘Enter anywhere creates the task with its body.

## Consequences
- Most Notion task bodies become editable in Atrium, and an edit keeps
  underline, colour and mentions in the blocks it changes.
- The dialect lives twice, in Rust and in JavaScript. The Rust side is the
  contract (it writes Notion); the JavaScript side only has to read what
  Rust writes and write what Rust reads. Both have round-trip checks on
  the same samples.
- Images are shown as cards with a link, not inline: the app's content
  security policy loads only its own images.
- Changing a table's cells replaces the table (Notion cannot insert rows
  in the middle), so comments on its rows are lost.
