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
| Status | Router, job, KB, first source and search eval done; eval set needs real captures; VPS embedder ready, not switched on |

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
  chunk --> emb["embedders in order:<br/>Mac Ollama → PC Ollama → VPS llama.cpp"]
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

### Embedders

All tiers serve one space, `qwen3-embedding-0.6b@1024` ([ADR 0008](../adr/0008-subscription-fallback-and-portable-embeddings.md)),
listed in `kb.embedders` and tried in order:

| Tier | Where | Kind | Notes |
|---|---|---|---|
| 1 | Mac, Ollama `qwen3-embedding:0.6b` (through the app's gate) | `ollama` | the default |
| 2 | desktop PC, Ollama | `ollama` | |
| 3 | VPS, llama.cpp `llama-server --embedding --pooling last` on `127.0.0.1:8090` | `openai` | CPU only, the last resort; ready but not switched on ([runbook](../deploy.md#vps-embedder-tier-3)) |
| 4 | a cloud host of the same model | `openai` | not configured |

- Tiers 1 to 3 run the very same GGUF file (Q8_0, SHA-256 `06507c7b…`).
  Vectors from Ollama and llama.cpp agree to a cosine similarity of about
  0.9995, so documents embedded on the Mac and queries embedded on the VPS
  compare fine (checked 2026-11-18).
- Documents are embedded as `title — heading` plus the chunk, with no
  prefix. Queries get Qwen3's instruction (`Instruct: Given a search query,
  retrieve relevant notes, pages and messages from a personal knowledge
  base\nQuery: `), added by the hub for every kind, so all tiers see the
  same input. Both servers append the end-of-text token the model is pooled
  on, and the hub normalises every vector.
- The `openai` kind sends 16 inputs per request, so a CPU server answers
  within the 120 s timeout. llama-server refuses inputs longer than its
  context (4096 tokens) where Ollama truncates them.

### Search eval

`kb-dev eval` measures search quality. It reads a file of cases (a query,
optional `project` and `sources` filters, the documents that should come
back, and superseded documents that must rank below them), builds a
knowledge base from a Markdown corpus (or copies an existing database
file), and prints recall@k, MRR, a per-kind breakdown and every failing
case. It runs keyword-only, and hybrid as well when the embedder answers,
and exits 1 when a mode is below its threshold in the cases file.

```sh
cargo run -p atrium-kb --bin kb-dev -- eval                      # Mac's Ollama on localhost, if up
cargo run -p atrium-kb --bin kb-dev -- --embedder none eval      # keyword only
cargo run -p atrium-kb --bin kb-dev -- --config config.yaml eval # the configured embedders
cargo run -p atrium-kb --bin kb-dev -- --embedder none eval --database data/atrium.sqlite --cases my-cases.json
```

The fixture in [`crates/kb/evals/`](../../crates/kb/evals/) is invented:
24 documents from three made-up projects (a photo archive, a hiking app, a
household budget): architecture decision records, three of them superseded
by later ones, plans and ambitions, and working notes. A file at
`corpus/<project>/<kind>/<name>.md` gets project `<project>`, source
`<kind>` and id `<project>/<kind>/<name>`. The 28 cases ask for meaning
without shared words (`semantic`), exact identifiers like `HB-417`
(`exact`), filtered searches (`filter`), and decisions whose replacement
must outrank them (`superseded`). A test runs the keyword-only eval on it
(`cargo test -p atrium-kb`).

Baseline (2026-11-18, k = 5):

| Mode | recall@5 | MRR | passed | gate |
|---|---|---|---|---|
| keyword only | 0.679 | 0.639 | 19/28 | recall 0.65, MRR 0.60 |
| hybrid, Qwen3 via Ollama | 0.875 | 0.742 | 22/28 | recall 0.85, MRR 0.70 |
| hybrid, Qwen3 via llama.cpp | 0.875 | 0.747 | 22/28 | same space, same gate |
| hybrid, mock embedder | 0.607 | 0.532 | 16/28 | none (bag of words) |

Exact identifiers pass in every mode. Superseded decisions are the weak
spot: two of the three replaced ADRs still outrank their successors with
embeddings, because nothing in search knows a document's status yet. When
you change chunking, ranking or ingestion, run the eval before and after;
raise the thresholds when a change lifts the numbers.

```sh
atrium-hub kb stats
atrium-hub kb search "<query>"
cargo run -p atrium-kb --bin kb-dev -- ingest-dir docs/    # local experiments
```

## Related

- [Hub](hub.md): when ingest runs and where search is exposed
- [Deploy runbook](../deploy.md#vps-embedder-tier-3): the VPS embedder
- [Connecting clients](../clients.md#mcp-tools): the `search_context` tool
- [Roadmap M2 and M9](../roadmap.md#m2-ai-layer--knowledge-base-foundation)
