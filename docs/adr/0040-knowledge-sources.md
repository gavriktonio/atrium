# 0040: Knowledge sources and a freeform Notion knowledge base

Status: Accepted (2026-11-18). Builds on [0008](0008-subscription-fallback-and-portable-embeddings.md)
(the embedding space) and [0012](0012-connection-layer-and-code-mode.md)
(operations are the contract); its status rows follow
[0039](0039-shared-calendars.md)'s control databases.

## Context
The knowledge base indexed one Notion page per project: the project page
itself, never its sub-pages, checked every 6 hours, searchable through
`knowledge.search` (`atrium search`, MCP `search_context`). Notes,
decisions, runbooks and wikis live elsewhere in Notion, often several
levels down or in databases, and agents could neither find nor read them
whole, let alone add to them.

The user wants a knowledge base **stored in Notion**: they edit it there,
agents read and write it through Atrium. Its structure is freeform. Any
page (with its sub-pages) or any database can be a source, and nothing
prescribes properties. Non-Notion sources (meeting notes, email, repo
docs, PDFs) are out of scope here.

Constraints: the hub has no public ingress for the API, so no Notion
webhooks. Every external write goes through the outbox and the audit log.
Reads are limited to the accounts a token may read, and archived projects
are left out unless asked for ([0020](0020-archived-projects-on-the-hub.md)).

## Decision

### Sources
A **knowledge source** is a Notion page or database of a configured
account. There are three kinds:

- **Rows of a Knowledge sources database**, named in config
  (`kb.sources: [{ database: notion:<account>/<data_source_id> }]`). Each
  row has a title, a link (a URL property; page, database or data source
  ids and `notion.so` / `app.notion.com` / `notion.site` URLs are
  accepted), an Enabled checkbox, a Purpose text (what lives there and
  what agents should write there), an optional Project (a project id or
  name, or a relation to the project page) and an `Atrium` text the hub
  writes back. Columns are found by tolerant name matching and by type,
  like the Calendar connections database. The status column is found by
  name only, because Atrium overwrites it. Other columns are allowed.
- **`kb.sources` entries with `account` and `link`** (and optional
  `name`, `purpose`, `project`, `enabled`), so the knowledge base works
  without the database.
- **Project pages** stay implicit sources, now with their sub-pages.

### Crawl
- A page source is the page and every sub-page, recursively, one document
  each. Databases inside it (`child_database`) give one document per row,
  and rows' sub-pages are followed. A database source is every row of
  every data source, with sub-pages.
- Never entered: task and calendar databases the registry knows, the
  calendar control databases, the time-tracking databases, the Knowledge
  sources databases, and trashed pages.
- **Dedup:** a page reachable from two sources is indexed once, by the
  source whose root is nearest (the more specific one). On a tie,
  explicit sources win over project pages.
- **Limits:** 8 levels below a root (a database is a level, its rows the
  next) and 1000 documents per source. Hitting one is logged, shown in
  `kb sources` and on the source's row.
- **Unchanged pages** (same `last_edited_time`, same renderer version) are
  not rendered again: their body and child list come from the last crawl.
- **Failures keep the last version**: of a page, a database, a whole
  source whose root fails, or every row source of an account whose
  Knowledge sources database fails.
- **Removal:** a full crawl deletes documents it no longer reaches. It
  does this only in accounts whose inventory is known: project documents
  after a successful discovery (as before), source documents after every
  Knowledge sources database of the account was read. It never deletes
  the documents of a source that failed. Disabling or removing a source
  removes its documents.

### Rendering: Notion's Markdown endpoint
Notion's API has `GET /v1/pages/{page_id}/markdown` ("Retrieve a page as
markdown", announced in the changelog on 2026-02-26 and opened to
internal integrations on 2026-03-02). It returns
`{ markdown, truncated, unknown_block_ids }` in one request, where the
block renderer needs one request per block with children. What the
docs say (checked on 2026-11-18):

- Its OpenAPI spec lists only `Notion-Version: 2026-03-11`. The client
  speaks 2025-09-03, so this one request is sent with 2026-03-11 and the
  rest of the client stays on its version. Moving the whole client is a
  separate change: 2026-03-11 also changes trash and append semantics.
- `markdown_version=v2` is passed explicitly. The `v1` default is
  deprecated and will be refused by the next version.
- Child pages and databases come as `<page url="…">Title</page>` and
  `<database url="…">Title</database>` tags. Blocks it cannot render
  (link previews, breadcrumbs, templates, beyond about 20,000 blocks) come
  as `<unknown …/>` tags, and the response sets `truncated`. The reference
  and the guide disagree on whether bookmarks and embeds are supported.
- Rate limits are the general ones (about 3 requests per second per
  integration).

Atrium uses it for knowledge documents. The tags become `Page: [Title](url)`
lines and the crawl's child list, and `<unknown>` tags are dropped. The
output has not been checked against a live workspace yet. When an account
gets a 400 from the endpoint (an unsupported version, say), the hub falls
back to the block renderer (`content.rs`, which now reports child pages and
databases too) for the rest of the run. The renderer version went to 2, so
every page is rendered once more.

### Documents
Every document carries its account, page id, URL, source (id and name),
breadcrumb path (titles from the source's root down to itself), parent
document, kind (`page` or `row`), database (id and name) for rows, and its
database properties as readable values. Those are select and status names,
dates, people's names, relation titles (from what the crawl knows, without
extra requests), numbers, `Yes`/`No`, URLs and file names. They are
stored in `kb_document_meta` and `kb_properties` (migration
`kb/0002_document_meta`), so filters and listings need no JSON parsing.
The document's own Markdown is stored as its body. The path and a compact
property header (`Status: Accepted · Tags: hosting`) are put in front of
every chunk for embedding and keyword search, so "accepted decisions about
hosting" finds the right rows. They are never part of the body.

### Freshness
- A **full crawl** shortly after the first registry refresh, then every 6
  hours (moves and removals).
- An **incremental pass every 5 minutes**. It queries known databases' rows by
  `last_edited_time` after a cursor, and Notion search (sorted by
  `last_edited_time`, descending, stopping at the cursor) for pages.
  Pages that are known, or whose parent page is known (through up to
  three blocks, for pages in columns), are re-read. Rows of a Knowledge
  sources database that changed get their source crawled right away.
  Moving a page renames nothing below it until the next full crawl.
- **Refresh now** (whole knowledge base, one source, one document) and
  **re-index one page** right after a write, as Rust functions for the
  operations to expose (`Knowledge::refresh`, `Knowledge::reindex_page`).

### Status on the rows
After every crawl, each Knowledge sources row whose text changed gets its
`Atrium` text: `✓ 42 pages indexed · 2026-11-18`, `Off: not indexed.`,
`⚠ Atrium cannot read this page or database…` (not shared with the
integration), `⚠ Set Link…`, or a read error with "the last version stays
searchable". These are written through the outbox (queue
`knowledge:<account>`, action `knowledge.source_status`) and the audit log,
in writable accounts only.

### Reading (part 2)
Operations, CLI commands and MCP tools over the Rust read API, all
limited to the caller's readable accounts and leaving archived projects
out:

- search with filters (project, source, path prefix, property equality),
  returning the best chunks with document id, title, URL, path, source and
  properties;
- get one document by id, Notion URL or page id: its Markdown (or one
  heading's section), properties, path, parent and children;
- list documents by source, parent, project or property, paged, in path
  order;
- list sources with their purpose, state, counts and last crawl;
- refresh.

`knowledge.search` keeps working unchanged for existing callers.

**Amendment (2026-11-18, part 2).** As built:
- Operations `knowledge.search` (extended), `knowledge.get`,
  `knowledge.list`, `knowledge.sources` and `knowledge.refresh`, all under
  the existing `search` scope: they read only what search could already
  find, and a new read scope would force every token to be reissued.
- `knowledge.refresh` is effect `local` under `search`: it changes only
  the hub's index, and the status text it may queue for source rows is
  what every scheduled crawl writes anyway. A token that reads every
  account crawls in full; any other crawls its accounts' sources (no
  removals outside a full crawl). It waits about 40 s, then answers
  `done: false` and lets the crawl finish in the background.
- Filters also take `under` (a document, which narrows to its source and
  path, or a path of titles), `parent`, `top_level`, `kind` and
  `database`; sources are named by id or name. `source` and `where` repeat
  in the query string.
- Search hits keep their old fields and gain `document_id`, `path`,
  `source_id`, `source_name`, `kind` and `properties`. The compatibility
  `Knowledge::search` is gone: the service maps the old call onto the
  filtered search.
- `knowledge.get` finds a document of an archived project when it is
  named, as `tasks.get` does; searches and listings leave them out.

### Writing (part 3)
Agents write knowledge through operations in three tiers, all through the
outbox and the audit log, each write followed by `reindex_page`:

- **Safe:** create a page under a page of a source, or a row in a
  source's database; append to a page. Agents may do these when the work
  calls for it.
- **Risky:** replace a body, change a title or properties, move a page.
  These need the user's go-ahead in the conversation, plus `expect_title`
  and the body version the agent read (the page's `last_edited_time`), so
  a page someone changed in the meantime is not overwritten.
- **Destructive:** delete, which moves the page to Notion's trash. The
  user is asked every time, one page at a time, never in bulk.
- **No schema changes:** agents never add, rename or remove database
  properties or databases.
- **Unprompted knowledge is only ever a new page.** An agent that wants
  to record something nobody asked for creates a page (where the
  source's Purpose says such things go). It never edits existing pages on
  its own.

### Amendment (part 3, 2026-11-18): how writing works
- The body version is the one `tasks.body` gives (a hash of the editable
  Markdown), not the page's `last_edited_time`, so a property edit does
  not invalidate a body read. `knowledge.body` reads it; replacing works
  only when the body is editable in the task-body dialect (a page with
  sub-pages is not: append to it instead).
- Writes need a scope of their own, `knowledge:write[:<account>]`. Only
  `*` covers it, so no existing token gains write access by itself.
- A create can also make a row of a database inside a source, and a
  child page of any document (rows included). Moves are for pages, under
  a page of the same account; rows stay in their database.
- Delete refuses a source's root and, unless the caller says
  `with_children`, a document with sub-pages or rows (checked in the
  index when asked and again in Notion when sent).
- Writes have their own outbox queue, `knowledge-write:<account>`, next to
  the status texts' `knowledge:<account>`. Moves use Notion's
  `POST /v1/pages/{id}/move`, not yet checked against a live workspace.

## Consequences
- Any Notion page or database becomes knowledge by adding a row, or a
  config line, and sharing it with the integration. The row says whether
  that worked.
- Far more documents than one per project. The crawl costs one request per
  page whose edit time is read, one per changed page (the Markdown
  endpoint) and one per 100 database rows. Unchanged pages cost no
  renders. The incremental pass costs a few requests every 5 minutes per
  account.
- A page reached from two sources moves to the more specific one. Its
  path and source change, its id does not.
- Breadcrumbs below a renamed or moved page are stale for up to 6 hours.
- The Markdown endpoint is used under a newer `Notion-Version` than the
  rest of the client. The block renderer stays: it is used whenever the
  endpoint is refused, and if the endpoint's output turns out poor on real
  pages, using it always is a small change. Moving the whole client to
  2026-03-11 needs its own change.
- Still to come: non-Notion sources (meeting notes, email summaries, repo
  docs, PDFs, a Markdown notes folder) stay in the roadmap as later work.
