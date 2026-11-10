// A lighter T3 Code for local models in Pi (docs/chat.md).
//
// T3 loads its own extension into every Pi thread. It registers T3's MCP
// tools (about 70 schemas) and adds a <t3_code_orchestration> section to
// the system prompt. A local model doing a chat needs neither and pays for
// both on every request. Pi's `--exclude-tools 'mcp__*,tool_search'` drops
// the tools; this extension drops the section. T3's extension loads after
// this one and sets the section after us, so we strip it from the request
// payload instead of from the prompt options.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const TAG = "<t3_code_orchestration>";
const SECTION = /\s*<t3_code_orchestration>[\s\S]*?<\/t3_code_orchestration>/g;

function strip(value: unknown): unknown {
  if (typeof value === "string") return value.includes(TAG) ? value.replace(SECTION, "") : value;
  if (Array.isArray(value)) return value.map(strip);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, v]) => [key, strip(v)]));
  }
  return value;
}

export default function t3Lite(pi: ExtensionAPI) {
  pi.on("before_provider_request", (event) => {
    if (!JSON.stringify(event.payload).includes(TAG)) return undefined;
    return strip(event.payload);
  });
}
