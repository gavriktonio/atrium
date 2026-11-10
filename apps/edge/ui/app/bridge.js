// @ts-check
// The only module that talks to Tauri: the dashboard commands
// (apps/edge/app/src/dashboard.rs) and their events. The UI never calls
// the hub itself; Rust owns the token, the cache and the write queue.

/**
 * @typedef {import("../types/views").View} View
 * @typedef {import("../types/views").Connection} Connection
 * @typedef {import("../types/views").Settled} Settled
 * @typedef {import("../types/views").AppInfo} AppInfo
 * @typedef {import("../types/views").FormOptions} FormOptions
 * @typedef {import("../types/views").UpdateTaskRequest} UpdateTaskRequest
 * @typedef {import("../types/views").TaskDraft} TaskDraft
 * @typedef {import("../types/views").CreateMeetingRequest} CreateMeetingRequest
 * @typedef {import("../types/views").UpdateMeetingRequest} UpdateMeetingRequest
 * @typedef {import("../types/views").TaskDetails} TaskDetails
 */

// @ts-ignore: injected by Tauri (app.withGlobalTauri).
const tauri = window.__TAURI__;

/** @template T @param {string} cmd @param {Record<string, unknown>} [args] @returns {Promise<T>} */
const call = (cmd, args) => tauri.core.invoke(cmd, args);

/** @template T @param {string} event @param {(payload: T) => void} fn @returns {Promise<() => void>} */
const on = (event, fn) => tauri.event.listen(event, (/** @type {{ payload: T }} */ e) => fn(e.payload));

export const api = {
  /** The cached view, refreshed in the background. @param {string} view @returns {Promise<View>} */
  view: (view) => call("dash_view", { view }),
  /** The cached view only. @param {string} view @returns {Promise<View>} */
  peek: (view) => call("dash_peek", { view }),
  /** Fetch now. @param {string} view @returns {Promise<View>} */
  refresh: (view) => call("dash_refresh", { view }),
  /** A task's properties, body and database, from the hub now. @param {string} task_ref @returns {Promise<TaskDetails>} */
  taskDetails: (task_ref) => call("dash_task_details", { task_ref }),
  /** @param {string} task_ref @param {UpdateTaskRequest} change @returns {Promise<string>} */
  updateTask: (task_ref, change) => call("dash_update_task", { task_ref, change }),
  /** @param {CreateMeetingRequest} request @returns {Promise<string>} */
  createMeeting: (request) => call("dash_create_meeting", { request }),
  /** @param {string} meeting_ref @param {UpdateMeetingRequest} change @returns {Promise<string>} */
  updateMeeting: (meeting_ref, change) => call("dash_update_meeting", { meeting_ref, change }),
  /** @param {string} meeting_ref @returns {Promise<string>} */
  deleteMeeting: (meeting_ref) => call("dash_delete_meeting", { meeting_ref }),
  /** @param {string} suggestion @param {TaskDraft} draft @returns {Promise<string>} */
  accept: (suggestion, draft) => call("dash_accept", { suggestion, draft }),
  /** @param {string} suggestion @returns {Promise<string>} */
  dismiss: (suggestion) => call("dash_dismiss", { suggestion }),
  /** @param {string} text @returns {Promise<string>} */
  quickAdd: (text) => call("dash_quick_add", { text }),
  /** @returns {Promise<Connection>} */
  connection: () => call("dash_connection"),
  /** @returns {Promise<FormOptions|null>} */
  formOptions: () => call("dash_form_options"),
  /** @returns {Promise<AppInfo>} */
  info: () => call("dash_info"),
  /** @param {string} link @returns {Promise<Connection>} */
  pair: (link) => call("dash_pair", { link }),
  /** @param {string} url @returns {Promise<void>} */
  openUrl: (url) => call("dash_open_url", { url }),
};

export const events = {
  /** @param {(names: string[]) => void} fn */
  viewsChanged: (fn) => on("views:changed", fn),
  /** @param {(s: Settled) => void} fn */
  writeSettled: (fn) => on("write:settled", fn),
  /** @param {(c: Connection) => void} fn */
  connectionChanged: (fn) => on("connection:changed", fn),
  /** @param {(error: string) => void} fn */
  pairFailed: (fn) => on("pair:failed", fn),
};

/** Tauri rejects a command with the error's message. @param {unknown} e */
export const message = (e) => (typeof e === "string" ? e : e instanceof Error ? e.message : String(e));
