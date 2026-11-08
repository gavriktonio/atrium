# 0003: AI provider policy

Status: Accepted (2026-11-08). Amended by [0007](0007-subscription-fallback-and-portable-embeddings.md):
the cloud fallback is the ChatGPT subscription via the Codex CLI, and
embeddings use Qwen3-Embedding-0.6B on the user's machines.

- Default provider: local Qwen (`qwen3.8:27b` on the Mac's Ollama, reached
  over the tailnet).
- Fallback: OpenAI, **for every job, including work data**, when the Mac is
  unreachable or the job is too hard for Qwen. The user accepts sending data
  to OpenAI.
- The privacy-class mechanism stays in the router (cheap to keep, so it can
  be tightened later), but every job defaults to `cloud-ok`.
- Embeddings: use the OpenAI embeddings API by default, so the VPS does no
  model inference. The provider is swappable (Mac Ollama, local ONNX).
- PDFs: text extraction on the hub. OCR of scanned PDFs runs on the Mac or
  in the cloud, never on the VPS.
