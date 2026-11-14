# AI and knowledge base

Two crates give the hub its intelligence. `atrium-ai` routes structured-output
jobs to a model, local Qwen first. `atrium-kb` is a knowledge base inside the
hub's SQLite file: chunked documents with FTS5 keyword search and
`sqlite-vec` vectors, searched together.

## At a glance

| | |
|---|---|
| Code | [`crates/ai`](../../crates/ai/), [`crates/kb`](../../crates/kb/), hub wiring in [`apps/hub/src/knowledge.rs`](../../apps/hub/src/knowledge.rs) |
| Track | C (M2) |
| Decisions | [0003](../adr/0003-ai-policy.md) AI policy, amended by [0008](../adr/0008-subscription-fallback-and-portable-embeddings.md) |
| Jobs | `guess_task_properties`; email classification (`email_triage`, `email_extract`, [email](email.md)) |
| Knowledge sources | Notion project pages of every account |
| Status | Router, job, KB and first source done; eval set needs real captures |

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
  src["Notion project pages<br/>(more sources in M9)"] --> md["rendered to Markdown"]
  md --> chunk["heading-aware chunks<br/>~500–800 tokens"]
  chunk --> fts[("FTS5")]
  chunk --> emb["embedders in order:<br/>Mac Ollama → PC Ollama"]
  emb --> vec[("sqlite-vec<br/>qwen3-embedding-0.6b@1024")]
  fts & vec --> search["search_context<br/>hybrid, filtered by the token's accounts"]
```

- Any source pushes documents through the `KnowledgeBase` trait
  (`crates/core/src/context.rs`).
- Chunks are keyword-searchable at once; vectors are backfilled when an
  embedder is reachable (retried every 15 min). An endpoint that fails is
  cooled down for a minute.
- Changing model creates a new embedding space and re-embeds into it; the
  old vectors stay until removed.

```sh
atrium-hub kb stats
atrium-hub kb search "<query>"
cargo run -p atrium-kb --bin kb-dev -- ingest-dir docs/    # local experiments
```

## Related

- [Hub](hub.md): when ingest runs and where search is exposed
- [Connecting clients](../clients.md#mcp-tools): the `search_context` tool
- [Roadmap M2 and M9](../roadmap.md#m2-ai-layer--knowledge-base-foundation)
