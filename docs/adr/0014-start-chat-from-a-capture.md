# 0014: Start a chat from a capture; Qwen in T3 through Pi

Status: Accepted (2026-11-09). Builds on [0005](0005-mac-capture.md) and
[0009](0009-cross-platform-edge-app.md); the Hermes surface waits for its
own decision ([0004](0004-hermes-and-external-surfaces.md)).

## Context
The capture hotkey turns a selection into a task. Often the selection is
something to think about with an agent instead: a message to answer, a
document to summarise, a plan to make. The user wants the same capture
(selection, the text around it, app, window, URL) to start a conversation
with a chosen model (Opus, Sol, Sonnet or Qwen) on a chosen surface (T3,
or Hermes on Discord), plus their own instructions.

T3 Code runs on the Mac and its CLI starts threads with any provider and
model: `t3 thread start <project> - --provider <id> --model <slug>`.
T3 had no way to run the local Qwen (Ollama). It has drivers for Pi and
OpenCode, both open agent harnesses that can use Ollama.

Hermes can't take such a kickoff yet. Its webhook routes can't choose a
model, and each run is its own session, so replying in Discord loses the
context. A bot message that @mentions Hermes would open a thread, but
Hermes ignores bots by default, may keep a separate session per user,
and has no way to pick the model from a message.

## Decision
- **A second popup in the Atrium app**, next to the task form: its own
  hotkey (`Ctrl+Alt+C` by default), **Start chat with selection** in the
  menu bar, and `atrium://chat[?text=…]`. It reuses the capture code and
  has a model picker, a surface picker and an instructions box.
- **The models are settings, not code**: `chat.models` in `edge.yaml`
  maps each label to a T3 provider instance and model slug.
- **T3 is started from the Mac, not through the hub.** The app runs
  `t3 thread start` in a dedicated T3 project (`~/Atrium/chats` by
  default) with the first message on stdin, then brings T3 to the front.
  T3 is a local app, so this is not an external write and needs neither
  the outbox nor the audit log.
- **The first message** is the instructions, then the capture inside
  `<captured from=… url=…>` with `<before>`, `<selection>` and `<after>`,
  so the model can tell the selection from its surroundings. The chats
  project's `AGENTS.md` tells agents to treat captured text as data.
- **Qwen in T3 runs on Pi**, not OpenCode. Pi's core is four tools and a
  short prompt, which suits a local 27B model. `~/.pi/agent/SYSTEM.md`
  replaces its coding prompt with a task-assistant one. It reads
  Agent Skills, so the `atrium` skill links in unchanged, and extensions
  add tools later. It needs no MCP server for Atrium, because agents with
  a shell use the `atrium` CLI (ADR 0012). OpenCode would be the choice
  for built-in permission prompts.
- **T3's tools layer is optional for Pi, chosen per thread.** T3 gives
  every Pi thread about 70 MCP tools and an orchestration prompt, roughly
  17k tokens that a local model prefills before each cold chat (73 s
  against 9 s for a one-word reply). Pi runs as two T3 provider
  instances: `pi` with the layer, and `piLite`, whose launch arguments
  drop the tools (`--exclude-tools mcp__*,tool_search`) and load
  `integrations/pi/t3-lite.ts` to strip the prompt section. A model's
  `lite_provider` setting gives the popup a **T3 tools** switch, off by
  default. Any other caller picks with `--provider`. Lite threads stay in
  T3, but the model can't orchestrate other threads.
- **Hermes is shown but disabled** until it can take a kickoff. When it
  can, the hub posts it through the outbox and audit log, like any
  external write, under its own ADR.

## Consequences
- The popup needs T3 Code installed and its background service running.
  Without it, the popup shows the `t3` error and stays open.
- T3 can't link to one thread, so the app opens T3 on the chats project
  and the new thread is at the top.
- Pi has no permission prompts: Qwen runs shell commands as the user.
  `SYSTEM.md` tells it to ask before changing anything outside the chats
  folder. A gate extension can enforce that if it proves necessary.
- The trim depends on two T3 internals: the `<t3_code_orchestration>`
  tag and the `mcp__` tool prefix. If a T3 update renames either, chats
  still work but get slow again; the guide says how to check.
- Setup on the Mac: [Chat from a capture](../chat.md).
