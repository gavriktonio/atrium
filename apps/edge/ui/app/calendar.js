// @ts-check
// Calendar entries (ADR 0016): the agenda for the next two weeks, the
// Schedule on Today, one entry's pane (edit, delete) and the New entry
// sheet. Times are instants from the hub, shown in the device's time; new
// times are sent with the device's offset and time zone. Notion calendars
// keep their own zone (the hub converts).

import { html, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { api, message } from "./bridge.js";
import { addDays, ago, daysFrom, daysOf, deviceZone, isNow, isPast, KIND, localInput, longDate, shortDate, whenLabel, withOffset } from "./format.js";
import { Dot, Empty, ICON, PendingTag } from "./parts.js";

/**
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").CalendarView} CalendarView
 * @typedef {import("../types/views").CalendarInfo} CalendarInfo
 * @typedef {import("../types/views").EventKind} EventKind
 * @typedef {import("../types/views").CreateMeetingRequest} CreateMeetingRequest
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {import("./parts.js").Ctx} Ctx
 */

/** @type {EventKind[]} */
const KINDS = ["meeting", "time_off", "deadline", "other"];

/** "Today", "Tomorrow", "Thu 12 Nov". @param {string} day @param {string} today */
const dayLabel = (day, today) => {
  const n = daysFrom(day, today);
  return n === 0 ? `Today · ${shortDate(day)}` : n === 1 ? `Tomorrow · ${shortDate(day)}` : longDate(day);
};

/** One entry in a list. @param {{ m: MeetingItem, ctx: Ctx, day?: string }} p */
export function MeetingRow({ m, ctx, day }) {
  const project = ctx.project(m.project);
  const sel = ctx.selected?.kind === "meeting" && ctx.selected.ref === m.ref;
  const open = () => ctx.select({ kind: "meeting", ref: m.ref });
  return html`
    <div class=${`row mrow${sel ? " sel" : ""}${isPast(m) ? " past" : ""}${isNow(m) ? " now" : ""}`} role="button" tabindex="0"
      onClick=${open} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && open()}>
      <span class=${`when${m.all_day ? " allday" : ""}`}>${whenLabel(m, day)}</span>
      <div class="row-main">
        <div class="row-title">${m.title}</div>
        <div class="row-meta">
          ${project ? html`<span><${Dot} id=${project.id} /> ${project.name}</span>` : m.project ? html`<span>${m.project}</span>` : null}
          ${m.kind && m.kind !== "meeting" && html`<span class=${`chip kind ${m.kind}`}>${KIND[m.kind]}</span>`}
          ${m.location && html`<span>${m.location}</span>`}
          <span>${m.calendar_name ?? m.account}</span>
        </div>
      </div>
      <div class="row-end">
        <${PendingTag} mark=${ctx.mark(m.ref)} />
        ${!m.writable && !m.ref.startsWith("new:") && ICON.lock}
      </div>
    </div>`;
}

/** Today's entries, on the Today view. @param {{ meetings: MeetingItem[], ctx: Ctx }} p */
export const Schedule = ({ meetings, ctx }) =>
  meetings.length
    ? html`<div class="sec">Schedule <span class="n">${meetings.length}</span></div>
        ${meetings.map((m) => html`<${MeetingRow} key=${m.ref} m=${m} ctx=${ctx} day=${ctx.today} />`)}`
    : null;

/** The agenda: every day with entries, from today. @param {{ data: CalendarView|null, ctx: Ctx }} p */
export function Calendar({ data, ctx }) {
  if (!data) return html`<${Empty} title="Nothing loaded yet">Your calendars show up here once the hub has answered.<//>`;
  if (!data.available) {
    return html`<${Empty} title="Calendars are not shared with this device">
      Give its token the calendar scopes on the hub: <code>atrium-hub token grant <name> --scope meetings:read --scope meetings:write</code><//>`;
  }
  /** @type {Map<string, MeetingItem[]>} */
  const byDay = new Map();
  for (const m of data.meetings) {
    for (const d of daysOf(m)) {
      if (d < data.from || d > data.to) continue;
      const list = byDay.get(d) ?? [];
      list.push(m);
      byDay.set(d, list);
    }
  }
  const days = [...byDay.keys()].sort();
  return html`
    ${days.map(
      (d) => html`<div class=${`sec dayhead${d === ctx.today ? " today" : ""}`} key=${d}>${dayLabel(d, ctx.today)} <span class="n">${byDay.get(d)?.length}</span></div>
        ${(byDay.get(d) ?? []).map((m) => html`<${MeetingRow} key=${`${d}:${m.ref}`} m=${m} ctx=${ctx} day=${d} />`)}`,
    )}
    ${!days.length && html`<${Empty} title="Nothing scheduled">No calendar entries in the next two weeks.<//>`}
    ${data.truncated && html`<div class="note">Only the first 500 entries are shown.</div>`}`;
}

/** The parts of a local datetime value. @param {string} local */
const split = (local) => ({ date: local.slice(0, 10), time: local.slice(11, 16) });

/** Date and time fields for an entry's time; calls `onChange` with a change. @param {{ m: MeetingItem, ro: boolean, onChange: (c: UpdateMeetingRequest) => void }} p */
function WhenFields({ m, ro, onChange }) {
  const start = split(localInput(m.start));
  const end = split(localInput(m.end));
  const zone = deviceZone();
  /** @param {string} date @param {string} time */
  const at = (date, time) => withOffset(`${date}T${time}`);
  if (m.all_day) {
    return html`
      <input type="date" id="meeting-date" value=${m.start_date} disabled=${ro}
        onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ date: e.currentTarget.value })} />
      <span class="hint">to</span>
      <input type="date" id="meeting-end-date" value=${m.end_date} min=${m.start_date} disabled=${ro}
        onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ end_date: e.currentTarget.value })} />
      <button class="mini" disabled=${ro} onClick=${() => onChange({ start: at(m.start_date, "09:00"), end: at(m.start_date, "10:00"), timezone: zone })}>Set a time</button>`;
  }
  return html`
    <input type="date" id="meeting-date" value=${start.date} disabled=${ro}
      onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ start: at(e.currentTarget.value, start.time), timezone: zone })} />
    <input type="time" id="meeting-start" value=${start.time} disabled=${ro}
      onChange=${(/** @type {any} */ e) => e.currentTarget.value && onChange({ start: at(start.date, e.currentTarget.value), timezone: zone })} />
    <span class="hint">–</span>
    <input type="time" id="meeting-end" value=${end.time} disabled=${ro}
      onChange=${(/** @type {any} */ e) => {
        const v = e.currentTarget.value;
        if (!v) return;
        // An end before the start means the next day.
        const day = v <= start.time ? addDays(start.date, 1) : start.date;
        onChange({ end: at(day, v), timezone: zone });
      }} />
    <button class="mini" disabled=${ro} onClick=${() => onChange({ date: start.date })}>All day</button>`;
}

/** One entry, editable when it is writable. @param {{ m: MeetingItem, ctx: Ctx, calendars: CalendarInfo[], onOpen: (url: string) => void }} p */
export function MeetingPane({ m, ctx, calendars, onOpen }) {
  const [title, setTitle] = useState(m.title);
  const [location, setLocation] = useState(m.location ?? "");
  const [confirm, setConfirm] = useState(false);
  useEffect(() => setTitle(m.title), [m.ref, m.title]);
  useEffect(() => setLocation(m.location ?? ""), [m.ref, m.location]);
  const ro = !m.writable;
  const cal = calendars.find((c) => c.ref === m.calendar);
  const fields = cal?.fields ?? [];
  const project = ctx.project(m.project);
  const google = m.ref.startsWith("google:");
  /** @param {UpdateMeetingRequest} change */
  const update = (change) => ctx.updateMeeting(m, change);
  const saveTitle = () => {
    const v = title.trim();
    if (v && v !== m.title) update({ title: v });
    else setTitle(m.title);
  };
  const saveLocation = () => {
    const v = location.trim();
    if (v === (m.location ?? "")) return;
    update(v ? { location: v } : { clear_location: true });
  };
  const why = m.ref.startsWith("new:")
    ? "Being created…"
    : google
      ? "Atrium can't change this event: it repeats, someone else organises it, or its calendar is read-only."
      : "This calendar is read-only in Atrium. Change the entry in Notion.";
  return html`
    <div class="dscroll">
      <div class="dtop">
        <span class="chip acct">${m.account}</span>
        <span class="grow">${m.calendar_name ?? m.calendar}</span>
        ${m.url && html`<button class="link" onClick=${() => m.url && onOpen(m.url)}>Open in ${google ? "Google" : "Notion"} ↗</button>`}
      </div>
      ${ro && html`<div class="ro">${ICON.lock}<span>${why}</span></div>`}
      <textarea class="title" id="meeting-title" rows="2" disabled=${ro} value=${title}
        onInput=${(/** @type {any} */ e) => setTitle(e.currentTarget.value)}
        onBlur=${saveTitle}
        onKeyDown=${(/** @type {KeyboardEvent} */ e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            /** @type {HTMLElement} */ (e.currentTarget).blur();
          }
        }}></textarea>
      <dl class="props">
        <dt>When</dt>
        <dd class="whenrow"><${WhenFields} m=${m} ro=${ro} onChange=${update} /></dd>
        ${(m.kind || fields.includes("kind")) &&
        html`<dt>Kind</dt>
          <dd>${fields.includes("kind") && !ro
            ? html`<select id="meeting-kind" onChange=${(/** @type {any} */ e) => update({ kind: /** @type {EventKind} */ (e.currentTarget.value) })}>
                ${!m.kind && html`<option value="" selected>None</option>`}
                ${KINDS.map((k) => html`<option value=${k} selected=${m.kind === k}>${KIND[k]}</option>`)}
              </select>`
            : m.kind ? KIND[m.kind] : "None"}</dd>`}
        ${(m.project || fields.includes("project")) &&
        html`<dt>Project</dt>
          <dd>${fields.includes("project") && !ro
            ? html`<select id="meeting-project" onChange=${(/** @type {any} */ e) => update(e.currentTarget.value ? { project: e.currentTarget.value } : { clear_project: true })}>
                <option value="" selected=${!m.project}>None</option>
                ${ctx.projects().map((p) => html`<option value=${p.id} selected=${m.project === p.id}>${p.name}</option>`)}
              </select>`
            : project ? html`<${Dot} id=${project.id} /> ${project.name}` : m.project ?? "None"}</dd>`}
        ${(m.location || fields.includes("location")) &&
        html`<dt>Where</dt>
          <dd>${fields.includes("location") && !ro
            ? html`<input type="text" id="meeting-location" value=${location} placeholder="Room, address or link"
                onInput=${(/** @type {any} */ e) => setLocation(e.currentTarget.value)} onBlur=${saveLocation}
                onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Enter" && /** @type {HTMLElement} */ (e.currentTarget).blur()} />`
            : m.location}</dd>`}
        ${m.attendees?.length
          ? html`<dt>With</dt><dd>${m.attendees.map((a) => html`<span class="person ro" key=${a}>${a.startsWith("email:") ? a.slice(6) : ctx.person(a)}</span>`)}</dd>`
          : null}
      </dl>
      <div><${PendingTag} mark=${ctx.mark(m.ref)} /></div>
      ${!ro &&
      html`<div class="actions">
        ${confirm
          ? html`<button class="btn danger" id="meeting-delete-confirm" onClick=${() => ctx.deleteMeeting(m)}>Delete ${google ? "from Google" : "(to Notion's trash)"}</button>
              <button class="btn" onClick=${() => setConfirm(false)}>Keep it</button>`
          : html`<button class="btn" id="meeting-delete" onClick=${() => setConfirm(true)}>Delete…</button>`}
      </div>`}
    </div>
    <div class="dfoot"><span>Edited ${ago(m.updated_at)}</span><code title="The entry's ref">${m.ref}</code></div>`;
}

/** The New entry sheet. @param {{ calendars: CalendarInfo[], ctx: Ctx, day?: string, offline: boolean, onClose: () => void, onAdded: (offline: boolean) => void }} p */
export function NewMeeting({ calendars, ctx, day, offline, onClose, onAdded }) {
  const writable = calendars.filter((c) => c.writable);
  const [title, setTitle] = useState("");
  const [calendar, setCalendar] = useState(writable[0]?.ref ?? "");
  const [allDay, setAllDay] = useState(false);
  const [date, setDate] = useState(day ?? ctx.today);
  const [endDate, setEndDate] = useState(day ?? ctx.today);
  const [start, setStart] = useState("10:00");
  const [end, setEnd] = useState("11:00");
  const [kind, setKind] = useState(/** @type {EventKind|""} */ (""));
  const [project, setProject] = useState("");
  const [location, setLocation] = useState("");
  const [error, setError] = useState(/** @type {string|null} */ (null));
  const ref = useRef(/** @type {HTMLInputElement|null} */ (null));
  useEffect(() => ref.current?.focus(), []);
  const cal = writable.find((c) => c.ref === calendar);
  const fields = cal?.fields ?? [];
  /** @param {string} v */
  const moveStart = (v) => {
    // Keep the length when the start moves.
    const [sh, sm] = start.split(":").map(Number);
    const [eh, em] = end.split(":").map(Number);
    const [nh, nm] = v.split(":").map(Number);
    const len = Math.max(15, eh * 60 + em - (sh * 60 + sm));
    const t = Math.min(23 * 60 + 59, nh * 60 + nm + len);
    setStart(v);
    setEnd(`${String(Math.floor(t / 60)).padStart(2, "0")}:${String(t % 60).padStart(2, "0")}`);
  };
  /** @param {Event} e */
  const submit = async (e) => {
    e.preventDefault();
    /** @type {CreateMeetingRequest} */
    const req = { title: title.trim(), calendar };
    if (allDay) {
      req.date = date;
      if (endDate > date) req.end_date = endDate;
    } else {
      const endDay = end <= start ? addDays(date, 1) : date;
      req.start = withOffset(`${date}T${start}`);
      req.end = withOffset(`${endDay}T${end}`);
      req.timezone = deviceZone();
    }
    if (kind && fields.includes("kind")) req.kind = kind;
    if (project && fields.includes("project")) req.project = project;
    if (location.trim() && fields.includes("location")) req.location = location.trim();
    try {
      await api.createMeeting(req);
      onAdded(offline);
      onClose();
    } catch (err) {
      setError(message(err));
    }
  };
  if (!writable.length) {
    return html`
      <div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && onClose()}>
        <div class="sheet">
          <h3>New entry</h3>
          <span class="hint">None of your calendars can take new entries from this device: a calendar must be writable on the hub, and this device's token needs <code>meetings:write</code> for its account.</span>
          <div class="actions"><button class="btn" onClick=${onClose}>Close</button></div>
        </div>
      </div>`;
  }
  return html`
    <div class="veil" onClick=${(/** @type {Event} */ e) => e.target === e.currentTarget && onClose()}>
      <form class="sheet newmeeting" onSubmit=${submit} onKeyDown=${(/** @type {KeyboardEvent} */ e) => e.key === "Escape" && onClose()}>
        <h3>${ICON.calendar}New entry</h3>
        <input type="text" id="new-meeting-title" ref=${ref} required placeholder="What is it?" value=${title}
          onInput=${(/** @type {any} */ e) => setTitle(e.currentTarget.value)} />
        <dl class="props">
          <dt>Calendar</dt>
          <dd><select id="new-meeting-calendar" onChange=${(/** @type {any} */ e) => setCalendar(e.currentTarget.value)}>
            ${writable.map((c) => html`<option value=${c.ref} selected=${c.ref === calendar}>${c.name} · ${c.account}</option>`)}
          </select></dd>
          <dt>When</dt>
          <dd class="whenrow">
            <input type="date" id="new-meeting-date" value=${date}
              onChange=${(/** @type {any} */ e) => {
                const v = e.currentTarget.value;
                if (!v) return;
                setDate(v);
                if (endDate < v) setEndDate(v);
              }} />
            ${allDay
              ? html`<span class="hint">to</span>
                  <input type="date" id="new-meeting-end-date" value=${endDate} min=${date}
                    onChange=${(/** @type {any} */ e) => e.currentTarget.value && setEndDate(e.currentTarget.value)} />`
              : html`<input type="time" id="new-meeting-start" value=${start} onChange=${(/** @type {any} */ e) => e.currentTarget.value && moveStart(e.currentTarget.value)} />
                  <span class="hint">–</span>
                  <input type="time" id="new-meeting-end" value=${end} onChange=${(/** @type {any} */ e) => e.currentTarget.value && setEnd(e.currentTarget.value)} />`}
            <label class="check-label"><input type="checkbox" id="new-meeting-all-day" checked=${allDay}
              onChange=${(/** @type {any} */ e) => setAllDay(e.currentTarget.checked)} /> All day</label>
          </dd>
          ${fields.includes("kind") &&
          html`<dt>Kind</dt>
            <dd><select id="new-meeting-kind" onChange=${(/** @type {any} */ e) => setKind(e.currentTarget.value)}>
              <option value="" selected=${!kind}>Default</option>
              ${KINDS.map((k) => html`<option value=${k} selected=${kind === k}>${KIND[k]}</option>`)}
            </select></dd>`}
          ${fields.includes("project") &&
          html`<dt>Project</dt>
            <dd><select id="new-meeting-project" onChange=${(/** @type {any} */ e) => setProject(e.currentTarget.value)}>
              <option value="" selected=${!project}>${cal?.project ? "The calendar's" : "None"}</option>
              ${ctx.projects().map((p) => html`<option value=${p.id} selected=${project === p.id}>${p.name}</option>`)}
            </select></dd>`}
          ${fields.includes("location") &&
          html`<dt>Where</dt>
            <dd><input type="text" id="new-meeting-location" value=${location} placeholder="Room, address or link"
              onInput=${(/** @type {any} */ e) => setLocation(e.currentTarget.value)} /></dd>`}
        </dl>
        <span class="hint">${cal?.connector === "notion"
          ? `Written to Notion in ${cal.timezone} time, then copied to Google.`
          : "Written to your Google calendar. Nobody is invited."}</span>
        ${error && html`<div class="err" role="alert">${error}</div>`}
        <div class="actions">
          <button type="button" class="btn" onClick=${onClose}>Cancel</button>
          <button class="btn primary" type="submit" disabled=${!title.trim() || !calendar}>Add</button>
        </div>
      </form>
    </div>`;
}
