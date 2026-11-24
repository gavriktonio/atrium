// What the dashboard's Tauri commands and events carry
// (apps/edge/client/src/{views,store,dashboard}.rs). The hub's own types
// come from api.d.ts, generated from docs/api/openapi.json.

import type { components } from "./api";

type S = components["schemas"];

export type TaskItem = S["TaskItem"];
export type TaskStatus = S["TaskStatus"];
export type TaskSize = S["TaskSize"];
export type TaskLink = S["TaskLink"];
export type TaskProgress = S["TaskProgress"];
export type Priority = S["Priority"];
export type TaskDraft = S["TaskDraft"];
export type TaskWarning = S["TaskWarning"];
export type ReviewCounts = S["ReviewCounts"];
export type PersonLoad = S["PersonLoad"];
export type CreateTaskRequest = Partial<S["CreateTaskRequest"]> & { title: string };
export type UpdateTaskRequest = Partial<S["UpdateTaskRequest"]>;
export type TaskBody = S["TaskBody"];
export type StatusOption = S["StatusOption"];
export type PropertyInfo = S["PropertyInfo"];

/** What the task pane reads from the hub when it opens (dash_task_details). */
export type TaskDetails = {
  task?: TaskItem | null;
  body?: TaskBody | null;
  database?: DatabaseInfo | null;
  error?: string | null;
};
export type FormOptions = S["FormOptions"];
export type PersonOption = S["PersonOption"];
export type ProjectInfo = S["ProjectInfo"];
export type DatabaseInfo = S["DatabaseInfo"];
export type SearchHit = S["SearchHit"];
export type FieldGuess = S["FieldGuess"];
export type CapturePayload = S["CapturePayload"];
export type ContainerRef = S["ContainerRef"];
export type MeetingItem = S["MeetingItem"];
export type EventKind = S["EventKind"];
export type CalendarInfo = S["CalendarInfo"];
export type CreateMeetingRequest = Partial<S["CreateMeetingRequest"]> & { title: string; calendar: string };
export type UpdateMeetingRequest = Partial<S["UpdateMeetingRequest"]>;
export type MeetingBody = S["MeetingBody"];

/** Where an inbox item came from. */
export type Origin =
  | (CapturePayload & { kind: "capture" })
  | { kind: "meeting"; note_id: string; event_id?: string | null; excerpt?: string | null }
  | {
      kind: "email";
      message_id: string;
      account?: string | null;
      thread_id?: string | null;
      from?: string | null;
      subject?: string | null;
      excerpt?: string | null;
      link?: string | null;
    }
  | { kind: "agent"; client: string };

/** One action an inbox item would take, tagged by `action` (ADR 0030). */
export type InboxAction =
  | (TaskDraft & { action: "create_task" })
  | { action: "update_task"; task: string; change: UpdateTaskRequest }
  | (CreateMeetingRequest & { action: "create_event" });

/** An inbox item as the hub sends it. */
export type InboxItem = Omit<S["InboxItem"], "action" | "source"> & {
  action?: InboxAction | null;
  source: Origin;
};
export type ItemHandoff = S["ItemHandoff"];
export type SkippedEmail = S["SkippedEmail"];
export type FeedbackReason = S["FeedbackReason"];
export type FeedbackRequest = S["FeedbackRequest"];
/** An item's email in full: work mail's from Apple Mail on the Mac, Gmail's from the hub. */
export type EmailView = {
  from: string | null;
  to: string[];
  cc: string[];
  subject: string;
  received_at: string | null;
  body: string | null;
  highlights: string[];
};
export type NoteSteps = S["NoteSteps"];
/** inbox.push_note: the entry it matched (neither), another one, or a new one. */
export type PushNoteRequest = { meeting?: string | null; create?: CreateMeetingRequest | null };

/** A suggestion as the hub sends it: the draft carries the `action` tag. */
export type Suggestion = Omit<S["Suggestion"], "action" | "origin"> & {
  action: TaskDraft & { action: "create_task" };
  origin: Origin;
};

export type TodayView = {
  view: "today";
  date: string;
  timezone: string;
  me?: string | null;
  tasks: TaskItem[];
  inbox: number;
  note?: string | null;
  /** Today's calendar entries, earliest first. */
  meetings: MeetingItem[];
  /** Whether the token may read calendar entries. */
  calendar: boolean;
};

export type CalendarView = {
  view: "calendar";
  from: string;
  to: string;
  timezone: string;
  meetings: MeetingItem[];
  truncated: boolean;
  calendars: CalendarInfo[];
  available: boolean;
  /** The month's first day, for a `month:YYYY-MM` view. */
  month?: string | null;
};

/** Every open task, everyone's. */
export type TasksView = { view: "tasks"; tasks: TaskItem[]; truncated: boolean };

export type FlaggedTask = TaskItem & { warnings: TaskWarning[] };

/** tasks.review for every project. */
export type ReviewView = {
  view: "review";
  date?: string | null;
  idle_days: number;
  stale_days: number;
  done_days: number;
  flagged: FlaggedTask[];
  done: TaskItem[];
  done_truncated: boolean;
  projects: { project: string; counts: ReviewCounts; people: PersonLoad[] }[];
  failed: string[];
};

/** Ready items, newest first; snoozed ones carry `snoozed_until`. `done`:
 * the meeting notes done in the last 14 days, last done first. */
export type InboxView = { view: "inbox"; items: InboxItem[]; done?: InboxItem[] };

export type ProjectsView = {
  view: "projects";
  projects: ProjectInfo[];
  databases: DatabaseInfo[];
  people: PersonOption[];
  me?: string | null;
};

export type ProjectView = {
  view: "project";
  project: string;
  tasks: TaskItem[];
  truncated: boolean;
  background: SearchHit[];
};

export type ViewData = TodayView | InboxView | ProjectsView | ProjectView | CalendarView | TasksView | ReviewView;

export type PendingState = "sending" | "waiting" | "saving";

export type Mark = {
  id: string;
  /** A task ref, a suggestion id, or a meeting ref (`new:<key>` while created). */
  target: string;
  state: PendingState;
  /** A quick add's text. */
  text?: string | null;
};

export type View = {
  key: string;
  data: ViewData | null;
  synced_at: string | null;
  pending: Mark[];
};

export type Connection = {
  configured: boolean;
  hub_url?: string | null;
  reachable?: boolean | null;
  live: boolean;
  synced_at?: string | null;
  queued: number;
  error?: string | null;
};

export type Settled = {
  id: string;
  target: string;
  ok: boolean;
  error?: string | null;
  /** What a create made: the new task's or entry's ref. */
  created?: string | null;
};

/** How a project is shown (apps/edge/client/src/prefs.rs). */
export type ProjectPrefs = {
  alias?: string | null;
  icon?: string | null;
  color?: number | null;
  group?: string | null;
  archived?: boolean;
};
export type ProjectGroup = { id: string; name: string; account: string };
export type Prefs = {
  projects: Record<string, ProjectPrefs>;
  groups: ProjectGroup[];
  ui: Record<string, unknown>;
  /** `device` or `hub`. */
  kept: string;
};

export type AppInfo = { os: string; version: string; hotkey?: string | null };

/** One model of the Start chat popup (`chat.models` in edge.yaml). */
export type ChatModel = { label: string; provider: string; model: string; lite_provider?: string | null };

/** edge.yaml (apps/edge/client/src/settings.rs), as dash_settings sends it. */
export type EdgeSettings = {
  hub_url?: string | null;
  hotkey: string;
  context_chars: number;
  selection_chars: number;
  chat: {
    hotkey: string;
    default_model: string;
    models: ChatModel[];
    t3: { command: string; project: string; default_model: string };
  };
  handoff: { targets: HandoffTarget[]; no_project: string; roots: string[] };
  /** The OpenWhispr watcher (M5). */
  meeting_notes?: { enabled: boolean; db: string; attendees?: boolean };
  /** Work mail from Apple Mail, classified on this Mac (M8). */
  work_mail?: WorkMailSettings;
  /** The gate other machines reach this machine's Ollama through. */
  ollama_gate?: { listen: string; ollama_url: string };
};

/** `work_mail` in edge.yaml (apps/edge/client/src/applemail.rs). */
export type WorkMailSettings = {
  enabled: boolean;
  /** The Mail account's UUID. */
  account?: string | null;
  mailbox: string;
  ollama_url: string;
  triage_model?: string | null;
  extract_model?: string | null;
  embed_model?: string | null;
  backfill_days: number;
  calendar?: string | null;
  endpoint: string;
};

/** One Apple Mail account (apps/edge/client/src/applemail.rs). */
export type MailAccount = { id: string; kind: string; name?: string | null; address?: string | null; inbox: number };

/** dash_work_mail (apps/edge/app/src/workmail.rs). */
export type WorkMailInfo = {
  status: {
    state: "" | "off" | "choose_account" | "needs_access" | "no_hub" | "waiting_for_mac" | "hub_unreachable" | "ok" | "error";
    message?: string | null;
    checked_at?: string | null;
    items: number;
    skipped: number;
    endpoint?: string | null;
  };
  access: boolean;
  accounts: MailAccount[];
};

/** Where one project's tasks run when handed off (`handoff.targets`). */
export type HandoffTarget = { project: string; path: string; base: string };

export type HandoffMode = "plan" | "do" | "research";

/** dash_handoff's request (apps/edge/client/src/handoff.rs). */
export type StartHandoff = {
  task_ref: string;
  model: string;
  mode: HandoffMode;
  note: string;
  t3_tools: boolean;
  project_name?: string | null;
  /** Another machine's id; none starts here. */
  machine?: string | null;
  /** A repository key; none runs in No project. */
  repo?: string | null;
};

/** dash_handoff_item's request: an inbox item and what to change (ADR 0030). */
export type StartItemHandoff = {
  item: string;
  model: string;
  comment: string;
  t3_tools: boolean;
  /** Another machine's id; none starts here. */
  machine?: string | null;
};

/** dash_handoff's answer: started here, or asked of another machine (`job`). */
export type HandoffStarted = {
  link?: string | null;
  branch?: string | null;
  warning?: string | null;
  job?: number | null;
  machine?: string | null;
};

export type HandoffMachine = S["HandoffMachine"];
export type HandoffJob = S["HandoffJob"];
export type HandoffJobState = S["HandoffJobState"];
export type ProjectRepo = S["ProjectRepo"];

/** dash_handoff_machines' answer (apps/edge/app/src/handoff.rs). */
export type HandoffMachines = {
  /** This machine's id, on a desktop. */
  this?: string | null;
  machines: HandoffMachine[];
  repo?: ProjectRepo | null;
  /** Every project's repository, by project id. */
  repos: Record<string, ProjectRepo>;
  error?: string | null;
};

/** The `handoff:changed` event. */
export type HandoffChanged = { job: number; machine: string; state: HandoffJobState; task: string };

/** dash_settings: the settings, where they are kept, and the permissions. */
export type SettingsInfo = {
  settings: EdgeSettings;
  file: string;
  /** macOS Accessibility; null where the OS has no such permission. */
  accessibility?: boolean | null;
  /** The desktop: the hotkeys and Start chat apply. */
  capture: boolean;
};
