# 0008: ChatGPT subscription fallback and portable embeddings

Status: Accepted (2026-11-08). Amends [0003](0003-ai-policy.md).

## Chat jobs
- Order stays the same: local Qwen on the Mac's Ollama first.
- The cloud fallback is the user's **ChatGPT subscription**, used through
  the official Codex CLI (`codex exec --output-schema`, ephemeral, read-only,
  in an empty temp dir). It must be logged in with "Sign in with ChatGPT"
  for the user running the hub. We do not lift its tokens or call private
  endpoints.
- Captured text and knowledge-base snippets are untrusted (prompt
  injection). `codex exec` is an agent with tools, and `-s read-only` only
  blocks writes, not reads. So the provider:
  - switches off every tool feature (`features.shell_tool`, `unified_exec`,
    `code_mode_host`, `view_image`, apps, plugins, browser/computer use,
    multi-agent, ...), web search and skills, and ignores user config and
    rules. Codex has no documented "no tools" switch. These flags were
    checked with `codex features list` on codex-cli 0.166, and the exec tool
    then fails closed;
  - passes the system prompt as `developer_instructions` and wraps the user
    content in an `<untrusted_input>` block;
  - reads the `--json` event stream and discards the answer if any tool
    item (command, file change, MCP or web call) appears.
  An ignored live test (`live_injection_cannot_read_files`) checks this
  against the real CLI. Remaining risk: new Codex versions can add tools or
  rename flags, so re-run that test after updating Codex. If it ever fails,
  switch `ai.cloud` to `openai`, which has no tools.
- The OpenAI API provider (Responses API, strict JSON schema) stays
  available as `ai.cloud: openai` for when an API key is preferred.
- Costs: each Codex call starts a process (a few seconds of overhead) and
  counts against the subscription's usage limits.

## Embeddings
- One **embedding space** at a time, named `<model>@<dimensions>`.
  Vectors are only compared within a space.
- Model: **Qwen3-Embedding-0.6B at 1024 dimensions** (Apache 2.0). It was
  picked because the same weights can run on every tier:
  1. the Mac's Ollama (`qwen3-embedding:0.6b`, ~640 MB, the default now),
  2. the desktop PC's Ollama,
  3. a CPU llama.cpp server on the VPS (small enough for 2 vCPU / 3.6 GiB),
  4. cloud hosts serving the same open model (OpenAI-compatible APIs).
- `kb.embedders` lists endpoints for the space in order; the hub falls
  through them, cooling down an endpoint for a minute after it fails.
  Only tiers 1–2 are configured today.
- Different quantisations of the same model give slightly different
  vectors; that is acceptable for retrieval within one space.
- Documents are stored and keyword-searchable even when no embedder is
  reachable; missing vectors are backfilled later.
- **Changing model** = new space: a new vec0 table is created, and a
  backfill re-embeds every chunk into it. The old space's vectors stay
  until removed, so switching back is cheap.

### Amendment (2026-11-18): tier 3
- Tier 3 is ready to switch on but not running: `deploy/provision-embedder.sh`
  and the [runbook](../deploy.md#vps-embedder-tier-3). Tiers 1–3 now use
  the identical Q8_0 GGUF file (Ollama's `qwen3-embedding:0.6b` is
  byte-for-byte Qwen's published Q8_0). Ollama and llama.cpp vectors for
  the same text agree to a cosine similarity of about 0.9995.
- Unlike Ollama, llama-server refuses an input longer than its context
  instead of truncating it. The VPS server is sized at 4096 tokens, well
  above a chunk. The `openai` kind now sends 16 inputs per request (was
  64), so a CPU server answers within the request timeout.

## Consequences
- No API key is needed to run Atrium's AI today.
- The VPS can embed without the Mac once tier 3 or 4 is set up.
