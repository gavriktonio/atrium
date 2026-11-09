// @ts-check
// Connection: which hub, whether it answers, what waits to be sent, and
// pairing this device with a link from `atrium-hub token create --qr`.

import { html, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { ago } from "./format.js";

/**
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").AppInfo} AppInfo
 */

/** One line for the sidebar and the status bar. @param {Connection} c */
export function statusLine(c) {
  if (!c.configured) return { title: "Not connected", detail: "Pair this device with a hub", cls: "off" };
  if (c.reachable === false) {
    return { title: "Hub unreachable", detail: `Data from ${ago(c.synced_at)}${c.queued ? ` · ${c.queued} waiting` : ""}`, cls: "offline" };
  }
  if (c.reachable == null) return { title: "Connecting…", detail: c.hub_url ?? "", cls: "" };
  return { title: "Connected", detail: `Synced ${ago(c.synced_at)}${c.live ? " · live" : ""}`, cls: "" };
}

/** @param {{ conn: Connection, info: AppInfo|null, onRefresh: () => void }} p */
export function Settings({ conn, info, onRefresh }) {
  const [link, setLink] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const s = statusLine(conn);
  /** @param {Event} e */
  const pair = async (e) => {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await api.pair(link.trim());
      setLink("");
    } catch (err) {
      setError(message(err));
    } finally {
      setBusy(false);
    }
  };
  return html`
    <div class="settings">
      <section class="panel">
        <h3><span class=${`sdot ${s.cls}`}></span>${s.title}</h3>
        <dl class="props">
          <dt>Hub</dt><dd><code>${conn.hub_url ?? "none"}</code></dd>
          <dt>Last sync</dt><dd>${ago(conn.synced_at)}</dd>
          <dt>Live updates</dt><dd>${conn.live ? "On" : "Off: refreshing when you open a view"}</dd>
          <dt>Waiting</dt><dd>${conn.queued ? `${conn.queued} change${conn.queued > 1 ? "s" : ""} to send` : "Nothing"}</dd>
          ${conn.error && html`<dt>Last error</dt><dd class="err">${conn.error}</dd>`}
        </dl>
        <div class="actions"><button class="btn" onClick=${onRefresh} disabled=${!conn.configured}>Refresh everything</button></div>
      </section>
      <section class="panel">
        <h3>${conn.configured ? "Connect to another hub" : "Connect this device"}</h3>
        <p class="hint">On the hub, run <code>atrium-hub token create ${info?.os ?? "phone"} --qr</code> with the
          scopes from the Atrium app guide, then scan the QR code, or paste the <code>atrium://pair?…</code> link here.
          The device needs Tailscale to reach the hub.</p>
        <form onSubmit=${pair} class="pair">
          <textarea id="pair-link" rows="3" placeholder="atrium://pair?hub=…&token=…" value=${link}
            onInput=${(/** @type {any} */ e) => setLink(e.currentTarget.value)} required></textarea>
          ${error && html`<div class="err" role="alert">${error}</div>`}
          <div class="actions"><button class="btn primary" type="submit" disabled=${busy || !link.trim()}>${busy ? "Connecting…" : "Connect"}</button></div>
        </form>
      </section>
      <p class="hint">Atrium ${info?.version ?? ""} on ${info?.os ?? ""}${info?.hotkey ? ` · capture with ${info.hotkey}` : ""}</p>
    </div>`;
}
