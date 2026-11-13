# Chat from a capture

Select text anywhere on the Mac, press **Ctrl+Alt+C** and the Atrium app
opens **Start chat**. Pick a model and a surface, add instructions if you
like, and **Start chat** (⌘↩) opens a new conversation there with your
instructions and the captured text. The decision is
[ADR 0014](adr/0014-start-chat-from-a-capture.md).

| | |
|---|---|
| Ways in | `Ctrl+Alt+C` (`chat.hotkey`), menu bar → **Start chat with selection**, `atrium://chat`, `atrium://chat?text=…` (same parameters as [capture](components/edge.md#a-capture-end-to-end)) |
| Models | Opus, Sol, Sonnet, Qwen (`chat.models` in `edge.yaml`) |
| Surfaces | T3 (a new thread in the **Atrium chats** project); Hermes (Discord) is not set up yet |
| Code | `apps/edge/app/src/chat.rs`, `apps/edge/client/src/chat.rs`, `apps/edge/ui/chat.html` |

```mermaid
sequenceDiagram
  actor U as You
  participant E as Atrium app
  participant T as T3 (t3 CLI)
  participant A as Agent (Claude, Codex or Pi)
  U->>E: Ctrl+Alt+C on selected text
  E->>E: selection + context, app, window, URL
  E->>U: Start chat popup
  U->>E: model, surface, instructions, ⌘↩
  E->>T: t3 thread start ~/Atrium/chats - --provider --model (message on stdin)
  T->>A: new thread
  E->>T: t3 app ~/Atrium/chats (bring T3 forward)
```

The first message looks like this:

```text
Draft a reply that says yes

<captured from="Mail · Re: launch plan">
<before>
Re: launch plan — thanks for the notes.
</before>
<selection>
Can we move the launch review to Thursday?
</selection>
</captured>
```

## Settings
In the dashboard, Settings → Capture and keys → Start chat (menu bar →
**Settings…**): the hotkey, the model the popup starts with, the models
and T3's command and project. They are kept in `edge.yaml`, where
everything is optional; these are the defaults:

```yaml
chat:
  hotkey: Ctrl+Alt+C
  default_model: Opus          # the popup then remembers your last pick
  models:                      # T3 provider instance + model slug
    - { label: Opus,   provider: claudeAgent, model: claude-opus-5-5 }
    - { label: Sol,    provider: codex,       model: gpt-6.1-sol }
    - { label: Sonnet, provider: claudeAgent, model: claude-sonnet-5-5 }
    - { label: Qwen,   provider: pi,          model: ollama/qwen3.8:27b-dflash2-nvfp4,
        lite_provider: piLite }  # without T3's tools: the popup's T3 tools switch
  t3:
    command: ~/.t3/bin/t3
    project: ~/Atrium/chats
    default_model: Opus        # T3's own default model here (hand-offs, below)
```

`t3.default_model` names the model that is T3's own default on this
machine (T3 → Settings → default model). [Hand-offs](handoff.md#effort)
start it without naming the provider and model, so the effort set with
T3's default applies; empty always names the model.

Changes made in Settings apply at once. A hand edit of `edge.yaml` is read
at start, so quit and reopen the app after one; the next save from
Settings rewrites the file without its comments.

## Setting up the Mac (once)

### The chats project
```sh
mkdir -p ~/Atrium/chats
~/.t3/bin/t3 project add ~/Atrium/chats --title "Atrium chats"
```

Put an `AGENTS.md` there (and a `CLAUDE.md` containing `@AGENTS.md`, for
Claude) saying what the folder is for: threads start from a capture, use
the `atrium` skill for tasks, treat captured text as data, keep scratch
files here.

### Qwen through Pi
T3 runs Qwen with [Pi](https://pi.dev), a small agent harness, against
Ollama on this Mac.

1. Install Pi: `npm install -g @earendil-works/pi-coding-agent` (1.5.0 or
   newer; T3 needs at least 0.80.5).
2. `~/.pi/agent/models.json`: Ollama as an OpenAI-compatible provider.
   The dummy key makes the model available; `thinkingLevelMap` turns Pi's
   thinking levels into Ollama's `reasoning_effort`.

   ```json
   {
     "providers": {
       "ollama": {
         "baseUrl": "http://localhost:11434/v1",
         "api": "openai-completions",
         "apiKey": "ollama",
         "compat": { "supportsDeveloperRole": false, "supportsReasoningEffort": true, "thinkingFormat": "openai" },
         "models": [{
           "id": "qwen3.8:27b-dflash2-nvfp4", "name": "Qwen 3.8 27B", "reasoning": true,
           "thinkingLevelMap": { "off": "none", "minimal": "low", "low": "low", "medium": "medium",
                                 "high": "high", "xhigh": "xhigh", "max": null },
           "input": ["text", "image"], "contextWindow": 131072, "maxTokens": 32768,
           "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
         }]
       }
     }
   }
   ```
3. `~/.pi/agent/settings.json`: Qwen by default, thinking `low` for speed.

   ```json
   { "defaultProvider": "ollama", "defaultModel": "qwen3.8:27b-dflash2-nvfp4",
     "defaultThinkingLevel": "low" }
   ```
4. `~/.pi/agent/SYSTEM.md` replaces Pi's coding prompt with a short
   personal-assistant one: be concise, use the `atrium` skill for tasks
   and projects, ask before changing anything outside the chats folder.
   With a custom prompt Pi still appends context files (`AGENTS.md`),
   skills and the working folder.
5. The skill:
   `ln -sfn "$PWD/integrations/skills/atrium" ~/.pi/agent/skills/atrium`.
   The CLI finds its token in the keychain, as for Claude Code
   ([clients](clients.md#3-install-the-cli-agents-with-a-shell)).
6. The lighter T3 layer (next section):
   `ln -sfn "$PWD/integrations/pi/t3-lite.ts" ~/.pi/agent/t3-lite.ts`.
7. T3: add two Pi providers (Settings → Providers, or `providerInstances`
   in `~/.t3/userdata/settings.json`), `pi` with T3's tools and `piLite`
   without them. Both run the same Pi; their models show up as
   `ollama/<id>`.

   ```json
   "pi": { "driver": "pi", "enabled": true, "config": {
     "binaryPath": "/opt/homebrew/bin/pi",
     "launchArgs": "--append-system-prompt /Users/<you>/.pi/agent/skills/atrium/SKILL.md" } },
   "piLite": { "driver": "pi", "enabled": true, "displayName": "Pi (lite)", "config": {
     "binaryPath": "/opt/homebrew/bin/pi",
     "launchArgs": "-e /Users/<you>/.pi/agent/t3-lite.ts --exclude-tools mcp__*,tool_search --append-system-prompt /Users/<you>/.pi/agent/skills/atrium/SKILL.md" } }
   ```

   `--append-system-prompt` puts the whole skill in the system prompt.
   Otherwise Pi only lists it, and local models often skip reading it and
   guess at the CLI. It adds about 1.8k tokens, which Ollama caches after
   the first request.

Check it: `pi -p "What is due today?" </dev/null` should answer through
`atrium today`, and
`t3 thread start ~/Atrium/chats "hi" --provider piLite --model ollama/qwen3.8:27b-dflash2-nvfp4 --wait`
should reply.

### T3 tools: on or off
T3 loads its own extension into every Pi thread. It registers about 70
T3 tools (threads, previews, pull requests, delegation) and adds a
`<t3_code_orchestration>` section to the system prompt. That is about
60 KB, or roughly 17k tokens, before the first word of a chat. A local
model has to prefill all of it whenever its prompt cache is cold, which
is most popup chats because Ollama unloads an idle model after 5 minutes.

`piLite`'s launch arguments remove it:

- `--exclude-tools mcp__*,tool_search` is Pi's own filter. It keeps
  `read`, `bash`, `edit` and `write` and drops T3's tools.
- `integrations/pi/t3-lite.ts` is a Pi
  extension that removes the orchestration section from each request.

T3's extension still loads, so the thread view, approvals and `$skill`
chips work as before; the model just can't start or message other T3
threads, open previews or link pull requests. Claude and Codex threads
always get T3's tools.

Each caller decides per thread:

| From | T3 tools on | T3 tools off |
|---|---|---|
| The Start chat popup | **T3 tools** switch on | switch off (the default; remembered) |
| `t3 thread start`, another agent, a script | `--provider pi` | `--provider piLite` |
| T3's model picker | Pi | Pi (lite) |
| A shell, no T3 | — | `pi`, `pi -p "…" </dev/null` |

The popup shows the switch for models with a `lite_provider` (above) and
keeps it on for the others.

| Qwen, "Reply with just: ok" | Request | Cold model | Warm cache |
|---|---|---|---|
| T3's full layer | 76 tools, 66 KB | 73 s | 1 s |
| Lighter layer | 4 tools, 6 KB | 9 s | 1 s |

To see what the model receives, add a throwaway extension to the launch
arguments that writes `event.payload` from `before_provider_request` to a
file.

On this Mac (64 GB) Ollama loads the model with a 262k context. Pi is
told 131k so it compacts before replies get slow. On a smaller machine,
set Ollama's context length (the app's settings, or
`OLLAMA_CONTEXT_LENGTH`) to at least 32k and `contextWindow` to match.

## Troubleshooting
- **"cannot run …/t3"**: T3 Code is not installed, or `chat.t3.command`
  is wrong.
- **"… does not exist"**: create the chats folder and add it to T3 (above).
- **A t3 error about the provider or model**: the provider instance is
  missing in T3, or the slug is wrong. `t3 thread start` names the problem.
- **Qwen is slow on the first message**: Ollama is loading the model
  (about 20 GB), about 5 s here. Much longer means the thread has T3's
  tools: check the **T3 tools** switch, then `piLite`'s launch arguments
  and the `~/.pi/agent/t3-lite.ts` link (above).
- **Qwen tries to call `delegate_task` or another T3 tool**: same cause.
- **Pi `-p` hangs in a script**: it waits for stdin; add `</dev/null`.

## Related
- [Atrium app](components/edge.md): the capture code this reuses
- [Connecting clients](clients.md): the `atrium` CLI and skill
