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
 * @typedef {import("../types/views").MeetingBody} MeetingBody
 * @typedef {import("../types/views").CreateTaskRequest} CreateTaskRequest
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("../types/views").SettingsInfo} SettingsInfo
 * @typedef {import("../types/views").EdgeSettings} EdgeSettings
 * @typedef {import("../types/views").WorkMailInfo} WorkMailInfo
 * @typedef {import("../types/views").StartHandoff} StartHandoff
 * @typedef {import("../types/views").StartItemHandoff} StartItemHandoff
 * @typedef {import("../types/views").InboxAction} InboxAction
 * @typedef {import("../types/views").InboxItem} InboxItem
 * @typedef {import("../types/views").PushNoteRequest} PushNoteRequest
 * @typedef {import("../types/views").SkippedEmail} SkippedEmail
 * @typedef {import("../types/views").FeedbackRequest} FeedbackRequest
 * @typedef {import("../types/views").EmailView} EmailView
 * @typedef {import("../types/views").HandoffStarted} HandoffStarted
 * @typedef {import("../types/views").HandoffMachines} HandoffMachines
 * @typedef {import("../types/views").HandoffJob} HandoffJob
 * @typedef {import("../types/views").HandoffChanged} HandoffChanged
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
  /** A Notion calendar entry's page body, from the hub now. @param {string} meeting_ref @returns {Promise<MeetingBody>} */
  meetingBody: (meeting_ref) => call("dash_meeting_body", { meeting_ref }),
  /** @param {string} task_ref @param {UpdateTaskRequest} change @returns {Promise<string>} */
  updateTask: (task_ref, change) => call("dash_update_task", { task_ref, change }),
  /** @param {CreateTaskRequest} request @returns {Promise<string>} */
  createTask: (request) => call("dash_create_task", { request }),
  /** Deletes a task (to Notion's trash), sent after `hold_ms` (its Undo) unless cancelled. @param {string} task_ref @param {number} [hold_ms] @returns {Promise<string>} */
  deleteTask: (task_ref, hold_ms) => call("dash_delete_task", { task_ref, hold_ms }),
  /** Takes back a held write before it is sent; false when it went already. @param {string} id @returns {Promise<boolean>} */
  cancel: (id) => call("dash_cancel", { id }),
  /** @param {CreateMeetingRequest} request @returns {Promise<string>} */
  createMeeting: (request) => call("dash_create_meeting", { request }),
  /** @param {string} meeting_ref @param {UpdateMeetingRequest} change @returns {Promise<string>} */
  updateMeeting: (meeting_ref, change) => call("dash_update_meeting", { meeting_ref, change }),
  /** @param {string} meeting_ref @returns {Promise<string>} */
  deleteMeeting: (meeting_ref) => call("dash_delete_meeting", { meeting_ref }),
  /** Accepts an inbox item with its action as edited, sent after `hold_ms` (its Undo) unless cancelled. @param {string} item @param {InboxAction|null} action @param {number} [hold_ms] @returns {Promise<string>} */
  accept: (item, action, hold_ms) => call("dash_accept", { item, action, hold_ms }),
  /** @param {string} item @param {number} [hold_ms] @returns {Promise<string>} */
  dismiss: (item, hold_ms) => call("dash_dismiss", { item, hold_ms }),
  /** Says why an item is wrong (ADR 0034); sent at once. @param {string} item @param {FeedbackRequest} feedback @returns {Promise<string>} */
  feedback: (item, feedback) => call("dash_feedback", { item, feedback }),
  /** An inbox item's email in full, with the passage to highlight. @param {string} account @param {string} message_id @param {string} title @param {string|null} excerpt @returns {Promise<EmailView>} */
  email: (account, message_id, title, excerpt) => call("dash_email", { account, message_id, title, excerpt }),
  /** Hides an item until `until` (RFC 3339), or brings it back (null). @param {string} item @param {string|null} until @param {number} [hold_ms] @returns {Promise<string>} */
  snooze: (item, until, hold_ms) => call("dash_snooze", { item, until, hold_ms }),
  /** The Skipped log for the last `days` days. @param {number} days @returns {Promise<SkippedEmail[]>} */
  skipped: (days) => call("dash_skipped", { days }),
  /** Makes an inbox item from a skipped email. @param {number} id @returns {Promise<InboxItem>} */
  promote: (id) => call("dash_promote", { id }),
  /** Pushes a meeting note's summary to Notion: to its entry, another one (`meeting`), or a new one (`create`). @param {string} item @param {PushNoteRequest} request @returns {Promise<InboxItem>} */
  pushNote: (item, request) => call("dash_push_note", { item, request }),
  /** Hands an inbox item off to an agent in T3, here or on another machine (ADR 0030). @param {StartItemHandoff} request @returns {Promise<HandoffStarted>} */
  handoffItem: (request) => call("dash_handoff_item", { request }),
  /** @param {string} text @returns {Promise<string>} */
  quickAdd: (text) => call("dash_quick_add", { text }),
  /** @returns {Promise<Connection>} */
  connection: () => call("dash_connection"),
  /** @returns {Promise<FormOptions|null>} */
  formOptions: () => call("dash_form_options"),
  /** @returns {Promise<AppInfo>} */
  info: () => call("dash_info"),
  /** A screen a link asked for while this page was loading (it starts the app). @returns {Promise<string|null>} */
  takeRoute: () => call("dash_take_route"),
  /** @param {string} link @returns {Promise<Connection>} */
  pair: (link) => call("dash_pair", { link }),
  /** @param {string} url @returns {Promise<void>} */
  openUrl: (url) => call("dash_open_url", { url }),
  /** How projects are shown and the display settings. @returns {Promise<Prefs>} */
  prefs: () => call("dash_prefs"),
  /** @param {Prefs} prefs @returns {Promise<Prefs>} */
  savePrefs: (prefs) => call("dash_save_prefs", { prefs }),
  /** Archives or restores a project on the hub, for every device. @param {string} project @param {boolean} archived @returns {Promise<string>} */
  archiveProject: (project, archived) => call("dash_archive_project", { project, archived }),
  /** The app's own settings (edge.yaml): hotkeys, capture, chat, the hub address. @returns {Promise<SettingsInfo>} */
  settings: () => call("dash_settings"),
  /** Saves and applies them at once. @param {EdgeSettings} settings @returns {Promise<SettingsInfo>} */
  saveSettings: (settings) => call("dash_save_settings", { settings }),
  /** The Accessibility permission; `ask` shows macOS's prompt and System Settings. @param {boolean} ask @returns {Promise<boolean|null>} */
  accessibility: (ask) => call("dash_accessibility", { ask }),
  /** The work-mail watcher: its status, Mail's accounts, Full Disk Access (desktop). @returns {Promise<WorkMailInfo>} */
  workMail: () => call("dash_work_mail"),
  /** Opens System Settings at Full Disk Access. @returns {Promise<void>} */
  fullDiskAccess: () => call("dash_full_disk_access"),
  /** Hands a task off to an agent in T3, here or on another machine (ADR 0023, 0025). @param {StartHandoff} request @returns {Promise<HandoffStarted>} */
  handoff: (request) => call("dash_handoff", { request }),
  /** The machines that can start a hand-off, and the project's repository. @param {string|null} project @returns {Promise<HandoffMachines>} */
  handoffMachines: (project) => call("dash_handoff_machines", { project }),
  /** A hand-off asked of another machine. @param {number} id @returns {Promise<HandoffJob>} */
  handoffJob: (id) => call("dash_handoff_job", { id }),
  /** Sets the repository a project's hand-offs run in (`""` clears it). @param {string} project @param {string} repo @param {string|null} base @returns {Promise<void>} */
  setProjectRepo: (project, repo, base) => call("dash_set_project_repo", { project, repo, base }),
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
  /** @param {(p: Prefs) => void} fn */
  prefsChanged: (fn) => on("prefs:changed", fn),
  /** A hand-off asked of a machine changed state. @param {(c: HandoffChanged) => void} fn */
  handoffChanged: (fn) => on("handoff:changed", fn),
  /** The menu bar asks for a screen (`settings/capture`). @param {(route: string) => void} fn */
  route: (fn) => on("route", fn),
};

/** Tauri rejects a command with the error's message. @param {unknown} e */
export const message = (e) => (typeof e === "string" ? e : e instanceof Error ? e.message : String(e));
