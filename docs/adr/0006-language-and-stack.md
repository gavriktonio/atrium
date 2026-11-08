# 0006: Language and stack

Status: **Proposed**, awaiting confirmation

Proposal: **Rust for the hub and the Mac edge app; TypeScript only for the
web UI.**

| | Rust | TypeScript |
|---|---|---|
| Memory on the 3.6 GiB VPS | ~10–30 MB | ~100–200 MB |
| Deploy | one static binary + systemd | Node runtime / container |
| Long-running sync reliability | strong (types, no GC pauses, explicit errors) | fine |
| Notion SDK | none current; write a thin typed client for API 2025-09-03 | official SDK |
| Google APIs | generated crates (`google-calendar3`, `google-gmail1`) + `yup-oauth2` | official `googleapis` |
| MCP | official Rust SDK (`rmcp`) | official TS SDK |
| Mac edge app | Tauri 2 (tray, global shortcut, webview UI) + `objc2` for the AX API | Electron (heavy) or Swift |
| UI iteration speed | slower | faster |

Extensibility in Rust: a stable plugin ABI doesn't exist, so connectors are
either:
1. **built in** (crates behind cargo features) for core systems like Notion,
   Google and OpenWhispr, or
2. **out-of-process plugins** that speak a documented protocol (JSON-RPC over
   stdio/HTTP, or MCP itself), so new tools can be added in **any language**
   without rebuilding the hub. WASM components are an option for later.

Shared types: the Rust API types export to TS via `ts-rs`/`specta` (or
OpenAPI via `utoipa`), so the web UI stays in sync.

Proposed crates: `tokio`, `axum`, `rusqlite` + `sqlite-vec`, FTS5,
`reqwest`, `serde`, `schemars`, `tracing`, `rmcp`, `tauri`.
