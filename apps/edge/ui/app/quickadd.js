// @ts-check
// Quick add: one sentence becomes a capture; the hub guesses the fields and
// the result waits in the Inbox for review.

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";

/** @param {{ onClose: () => void, onAdded: (offline: boolean) => void, offline: boolean }} p */
export function QuickAdd({ onClose, onAdded, offline }) {
  const [text, setText] = useState("");
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const ref = useRef(/** @type {HTMLTextAreaElement|null} */ (null));
  useEffect(() => ref.current?.focus(), []);
  /** @param {Event} e */
  const submit = async (e) => {
    e.preventDefault();
    try {
      await api.quickAdd(text);
      onAdded(offline);
      onClose();
    } catch (err) {
      setError(message(err));
    }
  };
  return html`
    <div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && onClose()}>
      <form class="sheet" onSubmit=${submit} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Escape" && onClose()}>
        <h3>New task</h3>
        <textarea id="quick-add" ref=${ref} required placeholder="e.g. Ask Priya for feedback on the take-home by Wednesday" value=${text}
          onInput=${(/** @type {any} */ e) => setText(e.currentTarget.value)}
          onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && (e.metaKey || e.ctrlKey) && submit(e)}></textarea>
        <span class="hint">The hub guesses the project, due date and priority; you review it in the Inbox.</span>
        ${error && html`<div class="err" role="alert">${error}</div>`}
        <div class="actions">
          <button type="button" class="btn" onClick=${onClose}>Cancel</button>
          <button class="btn primary" type="submit" disabled=${!text.trim()}>Add</button>
        </div>
      </form>
    </div>`;
}
