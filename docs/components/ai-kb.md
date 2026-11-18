# AI and knowledge base

Two crates give the hub its intelligence. `atrium-ai` routes structured-output
jobs to a model, local Qwen first. `atrium-kb` is a knowledge base inside the
hub's SQLite file: chunked documents with FTS5 keyword search and
`sqlite-vec` vectors, searched together.

## At a glance

| | |
|---|---|
| Code | [`crates/ai`](../../crates/ai/), [`crates/kb`](../../crates/kb/), hub wiring in [`apps/hub/src/knowledge/`](../../apps/hub/src/knowledge/mod.rs) |
| Track | C (M2) |
| Decisions | [0003](../adr/0003-ai-policy.md) AI policy, amended by [0008](../adr/0008-subscription-fallback-and-portable-embeddings.md); [0040](../adr/0040-knowledge-sources.md) knowledge sources |
| Jobs | `guess_task_properties`; email classification (`email_triage`, `email_extract`, [email](email.md)) |
| Knowledge sources | Any Notion page (with sub-pages) or database: project pages, a Knowledge sources database, `kb.sources` |
| Status | Router, job, KB, Notion knowledge sources and knowledge writes done; read operations next (M9); eval set needs real captures |

## AI router

```mermaid
flowchart TD
  job["Job: prompt template + JSON schema<br/>privacy class, hard flag"] --> r{"Router"}
  r -- "1st" --> q["Ollama on the Mac<br/>qwen3.8:27b over the tailnet"]
  q -- "unreachable, failed or job too hard" --> r2{"cloud-ok?"}
  r2 -- "yes" --> c["ai.cloud: codex (ChatGPT subscription, no tools)<br/>or openai (API key)"]
  r2 -- "local-only" --> u["Unavailable: the job waits<br/>in the hub's local_jobs queue"]
  q & c --> v["validate against the schema"]
```

- Every job defaults to `cloud-ok` ([ADR 0003](../adr/0003-ai-policy.md)).
  Email classification is `local-only`: the hub keeps such jobs in a
  persistent queue until the Mac answers ([local-only jobs](email.md#local-only-jobs)).
- The Codex fallback runs with every tool switched off and the captured text
  wrapped as untrusted input; any tool call discards the answer
  ([ADR 0008](../adr/0008-subscription-fallback-and-portable-embeddings.md)).
- While the Mac sleeps and no cloud fallback is set, captures still arrive,
  just without guesses.

### Prompts and evals

Prompts are versioned templates in [`crates/ai/prompts/`](../../crates/ai/prompts/README.md)
(`<job>/<version>/system.md` and `user.md`). A shipped version is never
edited: copy it to a new version and compare both with the eval harness.

```sh
cargo run -p atrium-ai --bin ai-eval
```

Eval cases live in `crates/ai/evals/`, anonymised. Due-date phrases are
resolved in Rust (`dates.rs`): the model only quotes "before Friday".
Email has its own invented set in `crates/ai/evals/email/`:

```sh
cargo run -p atrium-ai --bin email-eval            # against the Mac's Ollama
```

## Knowledge base

```mermaid
flowchart LR
  src["Knowledge sources:<br/>project pages, a Knowledge sources<br/>database, kb.sources"] --> crawl["recursive crawl<br/>pages, sub-pages, database rows"]
  crawl --> md["Markdown<br/>(Notion's Markdown endpoint)"]
  md --> chunk["heading-aware chunks<br/>~500–800 tokens,<br/>path + properties in front"]
  chunk --> fts[("FTS5")]
  chunk --> emb["embedders in order:<br/>Mac Ollama → PC Ollama"]
  emb --> vec[("sqlite-vec<br/>qwen3-embedding-0.6b@1024")]
  crawl --> meta[("kb_document_meta,<br/>kb_properties")]
  fts & vec & meta --> search["search, get, list<br/>filtered by the token's accounts"]
```

- Any source pushes documents through the `KnowledgeBase` trait
  (`crates/core/src/context.rs`).
- Chunks are keyword-searchable at once; vectors are backfilled when an
  embedder is reachable (retried every 15 min). An endpoint that fails is
  cooled down for a minute.
- Changing model creates a new embedding space and re-embeds into it; the
  old vectors stay until removed.

### Knowledge sources

A source is any Notion page or database of a configured account
([ADR 0040](../adr/0040-knowledge-sources.md)):

| Source | Where it is defined | Id |
|---|---|---|
| A project page | the registry (every project with a Notion page) | `project:<project>` |
| A row of a Knowledge sources database | `kb.sources: [{ database: notion:<account>/<data source> }]` | `row:<account>:<row page>` |
| A config entry | `kb.sources: [{ account, link, name?, purpose?, project?, enabled? }]` | `config:<account>:<page or database>` |

A Knowledge sources database has these columns. Names are matched
without regard to case; the first four are also found by type when no
name matches:

| Column | Type | What |
|---|---|---|
| title | title | the source's name (default: the page's or database's title) |
| `Link` (`Source`, `Page`, `URL`) | URL | a page, database or data source: its link or id (`notion.so`, `app.notion.com`, `notion.site`) |
| `Enabled` (`Active`) | checkbox | off: listed, not indexed (no checkbox: on) |
| `Purpose` (`Description`, `About`, `Notes`) | text | what lives there and what agents should write there |
| `Project` | select, text or relation | a project id, name or alias, or the project page |
| `Atrium` (`Status`) | text | written by Atrium: `✓ 42 pages indexed · 2026-11-18`, or what is wrong |

The status text goes through the outbox (`knowledge:<account>`,
`knowledge.source_status`) and the audit log, only when it changed and
only in writable accounts. [Deploy](../deploy.md#knowledge-sources) has
the setup steps.

### The crawl

- **Pages:** a page source is the page and every sub-page, one document
  each; databases on a page give one document per row; rows' sub-pages
  are followed. A database source is every row of every data source.
- **Never entered:** task and calendar databases the registry knows,
  calendar control and time-tracking databases, the Knowledge sources
  databases, trashed pages.
- **One document per page:** reached from two sources, a page goes to the
  one whose root is nearest; on a tie explicit sources beat project pages.
- **Limits:** 8 levels below a root (a database is a level) and 1000
  documents per source, logged and shown on the source.
- **Unchanged pages** (same `last_edited_time` and renderer) are not
  rendered again.
- **Failures keep the last version**, of a page and everything below it,
  of a source whose root fails, or of every row source when its database
  cannot be read.
- **Removal:** a full crawl deletes what it no longer reaches, in accounts
  whose inventory is known (discovery succeeded; every Knowledge sources
  database read), never for a failed source.
- **Rendering:** Notion's `GET /v1/pages/{id}/markdown` (one request, sent
  with `Notion-Version: 2026-03-11`, `markdown_version=v2`); its `<page>`
  and `<database>` tags become links and the child list. An account where
  it is refused falls back to the block renderer (`content.rs`).

| When | What |
|---|---|
| 30 s after the first registry refresh, then every 6 h | full crawl: every source, removals, statuses |
| every 5 min | incremental: rows of known databases edited since the cursor; Notion search by `last_edited_time` for known pages and new pages under known ones; changed Knowledge sources rows are crawled at once |
| on demand | `knowledge.refresh` (`atrium kb refresh`, MCP `refresh_knowledge`): a document, a source, or everything the token may read; `Knowledge::reindex_page` (after a write) |

### Documents

Each document is one page or row, id `notion:<account>:<page id>`, with
its own Markdown as the body and, in `kb_document_meta` and
`kb_properties`: account, page id, URL, source id and name, breadcrumb
path (titles from the source's root down), parent document, kind (`page`
or `row`), database (id and name) for rows, and every database property
as readable values (option names, dates, people's names, relation titles
when the crawl knows them, numbers, `Yes`/`No`, URLs). The path and a
compact header (`Status: Accepted · Tags: hosting`) go in front of every
chunk for embedding and keyword search, not into the body.

### Reading

The hub's `Knowledge` (in `apps/hub/src/knowledge/read.rs`) searches with
filters, gets one document by id, Notion URL or page id (whole or one
heading's section, with its parent and children), lists documents in path
order with paging, and lists sources with their purpose, state, counts and
last crawl. Every read takes a `ReadScope` from `service::knowledge_scope`:
the caller's readable accounts (their `tasks:read` accounts), archived
projects left out of searches and listings unless asked for. Operations
expose it (`apps/hub/src/service/knowledge.rs`), all under the `search`
scope:

| Operation | Route | CLI | MCP |
|---|---|---|---|
| `knowledge.search` | `GET /v1/search?q=` + filters, `limit` | `atrium kb search` (`atrium search` without filters) | `search_context` |
| `knowledge.list` | `GET /v1/knowledge/documents?` filters, `offset`, `limit` | `atrium kb list` | `list_documents` |
| `knowledge.get` | `GET /v1/knowledge/documents/{document}?section=` | `atrium kb get` | `get_document` |
| `knowledge.body` (for editing; see [Writing](#writing)) | `GET /v1/knowledge/documents/{document}/body` | `atrium kb body` | `get_knowledge_body` |
| `knowledge.sources` | `GET /v1/knowledge/sources` | `atrium kb sources` | `list_knowledge_sources` |
| `knowledge.refresh` | `POST /v1/knowledge/refresh` `{source \| document}` | `atrium kb refresh` | `refresh_knowledge` |

The filters of search and list: `project`; `source` (an id or name from
`knowledge.sources`, repeatable); `under` (a document, which also limits
to its source, or a path of titles such as `Wiki > Infra`); `where`
(`Name=Value` property equality, any case, repeatable, all must hold);
`parent` (direct children of a document); `top_level`; `kind` (`page` or
`row`); `database` (rows of one database); `include_archived`. Search
returns the best section of each document with its `document_id`, path,
source and properties, next to the fields it always had. A listing is
ordered by source, then path (a parent before its children), at most 200
a page, with `total` and `next_offset`. Getting a document by name reads
it even when its project is archived; an unknown section is a 400 that
lists the headings.

`knowledge.refresh` changes only the hub's index (effect `local`; the
crawl writes back source rows' status as every crawl does). A token that
reads every account crawls in full; others crawl their accounts' sources.
It waits about 40 s and answers `done: false` if the crawl is still
running, which then carries on in the background.

### Writing

Agents write knowledge through the outbox, in three tiers
([ADR 0040](../adr/0040-knowledge-sources.md); code in
`apps/hub/src/knowledge/write.rs` and `apps/hub/src/service/knowledge/write.rs`; types in `crates/core/src/knowledge.rs`):

| Tier | Operation | CLI | MCP tool | Guards |
|---|---|---|---|---|
| read for editing | `knowledge.body` | `atrium kb body` | `get_knowledge_body` | `search`; `editable`, `reason` and `version`, as `tasks.body` |
| safe | `knowledge.create` | `atrium kb new` | `create_knowledge_page` | the target is a source, a document or a database the crawl knows; row properties exist and name existing options; idempotency key |
| safe | `knowledge.append` | `atrium kb append` | `append_to_knowledge_page` | never repeated after an unclear outcome |
| risky, ask first | `knowledge.update` | `atrium kb edit` | `update_knowledge_page` | `expect_title`; a body only when editable and at the version read; properties only on rows |
| risky, ask first | `knowledge.move` | `atrium kb move` | `move_knowledge_page` | `expect_title`; pages only, under a page of the same account, never under itself, never a source's root |
| destructive, always ask | `knowledge.delete` | `atrium kb delete` | `delete_knowledge_page` | `expect_title`; one document to Notion's trash; never a source's root; sub-pages only with `with_children` (checked in the index and again in Notion) |

Every write needs `knowledge:write:<account>` (no other scope covers it;
[granting it](../clients.md#writing-to-the-knowledge-base)) and a writable
account, and never touches a task or calendar database. It is queued
(`knowledge-write:<account>`), sent, audited with the token's name, and
the page re-indexed at once (`Knowledge::reindex_page`), so a search right
after finds it. A moved page is placed under its new parent at once; the
paths of its sub-pages follow at the next full crawl. A write Notion
refuses for now answers `queued` and is retried every minute. A create
whose outcome Notion left unclear is looked for under its parent (same
title, created since) before anything is created again, and given up on
rather than duplicated. The asking itself is a rule for agents (the skill
and the tools' descriptions); the hub's guards limit the damage of a
mistake. Schemas, sources and bulk deletes are not offered.

```sh
atrium-hub kb sources                          # sources, state, counts
atrium-hub kb search "<query>" --property Status=Accepted --path "Wiki > Infra"
atrium-hub kb get <notion url or id> [--section Costs]
atrium-hub kb list --source <id> [--parent <doc id>]
atrium-hub kb refresh [--source <id> | --document <id> | --page <account>:<url>]
atrium-hub kb ingest                           # a full crawl now
atrium-hub kb stats
cargo run -p atrium-kb --bin kb-dev -- ingest-dir docs/    # local experiments
```

## Related

- [Hub](hub.md): when ingest runs and where search is exposed
- [Connecting clients](../clients.md#mcp-tools): the knowledge tools
- [CLI](cli.md): `atrium kb`
- [Roadmap M2](../roadmap.md#m2-ai-layer--knowledge-base-foundation) and [M9](../roadmap.md#m9-knowledge-base-in-notion)
