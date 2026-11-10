// What the dashboard's Tauri commands and events carry
// (apps/edge/client/src/{views,store,dashboard}.rs). The hub's own types
// come from api.d.ts, generated from docs/api/openapi.json.

import type { components } from "./api";

type S = components["schemas"];

export type TaskItem = S["TaskItem"];
export type TaskStatus = S["TaskStatus"];
export type Priority = S["Priority"];
export type TaskDraft = S["TaskDraft"];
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

/** A suggestion as the hub sends it: the draft carries the `action` tag. */
export type Suggestion = Omit<S["Suggestion"], "action" | "origin"> & {
  action: TaskDraft & { action: "create_task" };
  origin:
    | (CapturePayload & { kind: "capture" })
    | { kind: "meeting"; note_id: string; event_id?: string | null }
    | { kind: "email"; message_id: string }
    | { kind: "agent"; client: string };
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
};

export type InboxView = { view: "inbox"; suggestions: Suggestion[] };

export type ProjectCount = { project: string; open: number; overdue: number };

export type ProjectsView = {
  view: "projects";
  projects: ProjectInfo[];
  databases: DatabaseInfo[];
  people: PersonOption[];
  me?: string | null;
  counts: ProjectCount[];
  truncated: boolean;
};

export type ProjectView = {
  view: "project";
  project: string;
  tasks: TaskItem[];
  truncated: boolean;
  background: SearchHit[];
};

export type ViewData = TodayView | InboxView | ProjectsView | ProjectView | CalendarView;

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

export type Settled = { id: string; target: string; ok: boolean; error?: string | null };

export type AppInfo = { os: string; version: string; hotkey?: string | null };
