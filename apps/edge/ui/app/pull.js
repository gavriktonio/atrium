// @ts-check
// Pull to refresh on a touch screen: a drag down from the top of a
// screen's list reads everything from the hub again. Its own component, so
// following the finger re-renders only the little pill that says so.

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { ICON } from "./parts.js";

/** How far to pull, in px after the drag's damping, before letting go refreshes. */
const PULL = 64;

/** @param {{ refresh: () => void }} p */
export function Pull({ refresh }) {
  const [dy, setDy] = useState(0);
  const fn = useRef(refresh);
  fn.current = refresh;
  useEffect(() => {
    /** @type {HTMLElement|null} */
    let el = null;
    let x0 = 0;
    let y0 = -1;
    let d = 0;
    const start = (/** @type {TouchEvent} */ e) => {
      const t = /** @type {HTMLElement} */ (e.target);
      el = t.closest?.(".main .vbody") ?? null;
      y0 = el && el.scrollTop <= 0 && e.touches.length === 1 ? e.touches[0].clientY : -1;
      x0 = e.touches[0]?.clientX ?? 0;
      d = 0;
    };
    const move = (/** @type {TouchEvent} */ e) => {
      if (y0 < 0 || !el) return;
      const my = e.touches[0].clientY - y0;
      const mx = Math.abs(e.touches[0].clientX - x0);
      // A scroll, or a row being swiped sideways, is not a pull.
      if (el.scrollTop > 0 || my <= 0 || (d === 0 && mx > my)) {
        y0 = d ? y0 : -1;
        if (d) setDy((d = 0));
        return;
      }
      d = Math.min(my * 0.5, PULL * 1.5);
      setDy(d);
    };
    const end = () => {
      if (y0 >= 0 && d >= PULL) fn.current();
      y0 = -1;
      if (d) setDy((d = 0));
    };
    document.addEventListener("touchstart", start, { passive: true });
    document.addEventListener("touchmove", move, { passive: true });
    document.addEventListener("touchend", end);
    document.addEventListener("touchcancel", end);
    return () => {
      document.removeEventListener("touchstart", start);
      document.removeEventListener("touchmove", move);
      document.removeEventListener("touchend", end);
      document.removeEventListener("touchcancel", end);
    };
  }, []);
  if (!dy) return null;
  const ready = dy >= PULL;
  return html`<div class=${`ptr${ready ? " on" : ""}`} style=${`--py:${dy}px`} aria-hidden="true">${ICON.down}${ready ? "Let go to refresh" : "Pull to refresh"}</div>`;
}
