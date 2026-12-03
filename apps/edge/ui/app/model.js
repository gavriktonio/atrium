// @ts-check
// What every screen derives from the cached views and the preferences:
// projects as Atrium shows them (alias, icon, colour, group; archived comes
// from the hub), the
// sidebar's tree of accounts, groups and projects, the project filter,
// whose task is whose, and one list of every known task.

import { addDays, dueClass, isOpen, hue, rank } from "./format.js";

/**
 * @typedef {import("../types/views").TaskItem} TaskItem
 * @typedef {import("../types/views").ProjectInfo} ProjectInfo
 * @typedef {import("../types/views").DatabaseInfo} DatabaseInfo
 * @typedef {import("../types/views").StatusOption} StatusOption
 * @typedef {import("../types/views").Prefs} Prefs
 * @typedef {import("../types/views").ProjectGroup} ProjectGroup
 * @typedef {import("../types/views").MeetingItem} MeetingItem
 * @typedef {import("../types/views").TaskStatus} TaskStatus
 *
 * @typedef {{
 *   id: string, name: string, full: string, alias: string, account: string,
 *   icon: string, color: number, group: string, archived: boolean,
 *   people: string[], databases: string[], writable: boolean, statuses: StatusOption[],
 * }} Project
 * @typedef {{ account: string, groups: (ProjectGroup & { projects: Project[] })[], projects: Project[] }} AccountTree
 * @typedef {"mine"|"others"|"all"} Scope
 */

/** Projects as Atrium shows them, in the hub's order. @param {ProjectInfo[]} infos @param {DatabaseInfo[]} dbs @param {Prefs} prefs @returns {Project[]} */
export function projectsOf(infos, dbs, prefs) {
  return infos.map((p) => {
    const pref = prefs.projects[p.id] ?? {};
    const own = dbs.filter((d) => p.databases.includes(d.ref));
    const first = own.find((d) => d.ref === p.databases[0]) ?? own[0];
    return {
      id: p.id,
      full: p.name,
      alias: pref.alias ?? "",
      name: pref.alias || p.name,
      account: p.account ?? first?.account ?? "",
      icon: pref.icon ?? "",
      color: pref.color ?? hue(p.id),
      group: pref.group && prefs.groups.some((g) => g.id === pref.group) ? pref.group : "",
      archived: !!p.archived,
      people: p.people ?? [],
      databases: p.databases,
      writable: own.some((d) => d.writable),
      statuses: first?.statuses ?? [],
    };
  });
}

/** Accounts (work first, then the rest by name), their groups and projects. @param {Project[]} projects @param {ProjectGroup[]} groups @returns {AccountTree[]} */
export function treeOf(projects, groups) {
  const live = projects.filter((p) => !p.archived);
  const accounts = [...new Set([...live.map((p) => p.account), ...groups.map((g) => g.account)])]
    .filter(Boolean)
    .sort((a, b) => (a === "work" ? -1 : b === "work" ? 1 : a.localeCompare(b)));
  return accounts.map((account) => {
    const ps = live.filter((p) => p.account === account);
    const gs = groups.filter((g) => g.account === account).map((g) => ({ ...g, projects: ps.filter((p) => p.group === g.id) }));
    return { account, groups: gs, projects: ps.filter((p) => !gs.some((g) => g.id === p.group)) };
  });
}

/** Projects in sidebar order. @param {AccountTree[]} tree */
export const ordered = (tree) => tree.flatMap((a) => [...a.groups.flatMap((g) => g.projects), ...a.projects]);

/** The project ids a filter line stands for. @param {AccountTree[]} tree @param {"account"|"group"|"project"} kind @param {string} id */
export function idsOf(tree, kind, id) {
  if (kind === "account") return ordered(tree.filter((a) => a.account === id)).map((p) => p.id);
  if (kind === "group") return tree.flatMap((a) => a.groups.filter((g) => g.id === id).flatMap((g) => g.projects.map((p) => p.id)));
  return [id];
}

/** What the filter shows, by name in sidebar order: whole accounts, whole groups, then single projects. @param {AccountTree[]} tree @param {Set<string>} focus */
export function focusLabel(tree, focus) {
  if (!focus.size) return "All projects";
  const names = [];
  const has = (/** @type {Project} */ p) => focus.has(p.id);
  for (const a of tree) {
    const every = ordered([a]);
    if (every.length && every.every(has)) {
      names.push(a.account[0].toUpperCase() + a.account.slice(1));
      continue;
    }
    for (const g of a.groups) names.push(...(g.projects.length && g.projects.every(has) ? [g.name] : g.projects.filter(has).map((p) => p.name)));
    names.push(...a.projects.filter(has).map((p) => p.name));
  }
  return names.length > 2 ? `${names.slice(0, 2).join(", ")} +${names.length - 2}` : names.join(", ") || "No projects";
}

/**
 * Everything the screens ask about tasks and projects.
 * @typedef {ReturnType<typeof makeModel>} Model
 */

/**
 * @param {{
 *   projects: Project[], groups: ProjectGroup[], me: string|null, today: string,
 *   tasks: TaskItem[], focus: Set<string>, mineRule: boolean,
 *   people: Map<string, string>, flags: Map<string, import("../types/views").TaskWarning[]>,
 *   databases?: DatabaseInfo[],
 * }} o
 */
export function makeModel({ projects, groups, me, today, tasks, focus, mineRule, people, flags, databases = [] }) {
  const byId = new Map(projects.map((p) => [p.id, p]));
  const tree = treeOf(projects, groups);
  const live = ordered(tree);
  const liveIds = new Set(live.map((p) => p.id));
  /** @param {string|null|undefined} id @returns {Project} */
  const project = (id) =>
    (id && byId.get(id)) || {
      id: id ?? "", name: id || "No project", full: "", alias: "", account: "", icon: "", color: 8, group: "",
      archived: false, people: [], databases: [], writable: false, statuses: [],
    };
  /** Not archived, and shown by the project filter. A task without a project belongs to its account. @param {string|null|undefined} pid @param {string} [account] */
  const inFocus = (pid, account) => {
    if (pid && byId.get(pid)?.archived) return false;
    if (!focus.size) return true;
    if (pid && byId.has(pid)) return focus.has(pid);
    return [...focus].some((id) => byId.get(id)?.account === account);
  };
  /** Assigned to you, or unassigned in a writable project without a people field (a setting). @param {TaskItem} t */
  const isMine = (t) => {
    const a = t.assignees ?? [];
    if (me && a.includes(me)) return true;
    if (!me && !a.length) return true;
    const p = byId.get(t.project ?? "");
    return mineRule && !a.length && !!p && !p.people.length && p.writable;
  };
  /** @param {TaskItem} t */
  const isOthers = (t) => (t.assignees ?? []).length > 0 && !(me && (t.assignees ?? []).includes(me));
  /** @param {TaskItem} t @param {Scope} s */
  const scopeOk = (t, s) => (s === "mine" ? isMine(t) : s === "others" ? isOthers(t) : true);
  const every = tasks.filter((t) => !(t.project && byId.get(t.project)?.archived));
  const shown = every.filter((t) => inFocus(t.project, t.account));
  /** @param {string} id */
  const person = (id) => people.get(id) ?? id;
  /** The task's database, from its ref (`connector:account:database:page`). @param {TaskItem} t */
  const dbOf = (t) => {
    const ref = t.ref.split(":").slice(0, 3).join(":");
    return databases.find((d) => d.ref === ref);
  };
  /**
   * Why a task cannot move to a project, or null when it can: it stays in
   * its database, which needs a project property, in the project's workspace.
   * @param {TaskItem} t @param {string} pid @returns {string|null}
   */
  const whyNotMove = (t, pid) => {
    const P = project(pid);
    if (t.ref.startsWith("new:")) return "Still being created";
    if (!t.writable) return "Read-only in Atrium";
    if (t.project === pid) return `Already in ${P.name}`;
    const db = dbOf(t);
    if (!db?.project_field) return `${db?.name ?? "Its database"} has no project property, so its tasks stay in ${project(t.project).name}`;
    if (!P.databases.includes(db.ref) && P.account !== db.account) return `${P.name} is in another Notion workspace`;
    return null;
  };
  return {
    me, today, projects, live, liveIds, tree, groups, focus, flags,
    project, inFocus, isMine, isOthers, scopeOk, person, dbOf, whyNotMove,
    /** First name. @param {string} id */
    first: (id) => person(id).split(/[\s_@]+/)[0],
    /** Every task not archived, filter or not. */
    every,
    /** Every task the project filter shows. */
    shown,
    /** @param {string} ref */
    task: (ref) => tasks.find((t) => t.ref === ref),
    /** A meeting is shown when its project is, or, without one, its account. @param {MeetingItem} m */
    meetingShown: (m) => inFocus(m.project, m.account),
    /** Your open tasks per project, for the sidebar and the project filter. @param {string[]} ids */
    openIn: (ids) => every.filter((t) => isOpen(t.status) && isMine(t) && ids.includes(t.project ?? "")).length,
  };
}

/** @typedef {"overdue"|"today"|"week"|"later"|"none"} DueBucket */

/** @param {TaskItem} t @param {string} today @returns {DueBucket} */
export const dueBucket = (t, today) => (!t.due ? "none" : t.due < today ? "overdue" : t.due === today ? "today" : t.due <= addDays(today, 7) ? "week" : "later");

/** @type {Record<DueBucket, string>} */
export const DUE = { overdue: "Overdue", today: "Today", week: "Next 7 days", later: "Later", none: "No date" };

/** @type {Record<string, (a: TaskItem, b: TaskItem) => number>} */
export const SORT = {
  pri: (a, b) => rank(a.priority) - rank(b.priority) || cmp(b.updated_at, a.updated_at),
  upd: (a, b) => cmp(b.updated_at, a.updated_at),
  due: (a, b) => cmp(a.due ?? "9", b.due ?? "9") || rank(a.priority) - rank(b.priority),
  title: (a, b) => a.title.localeCompare(b.title),
};

/** Where a to-do stands among the to-do statuses: Next first, Someday last. @param {TaskItem} t */
export const todoRank = (t) => ({ next: 0, someday: 2 })[t.status_option?.toLowerCase() ?? ""] ?? 1;

/** A to-do list's order: Next, then the other to-dos, then Someday, each in `sort`. @param {(a: TaskItem, b: TaskItem) => number} sort */
export const byTodo = (sort) => (/** @type {TaskItem} */ a, /** @type {TaskItem} */ b) => todoRank(a) - todoRank(b) || sort(a, b);

/** @param {string} a @param {string} b */
export const cmp = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

/** The due class only for open tasks. @param {TaskItem} t @param {string} today */
export const dueCls = (t, today) => (t.due && isOpen(t.status) ? dueClass(t.due, today) : "");

/**
 * One list of every task the views know, newest copy first: the open tasks,
 * each project page, Review's flagged and recently done ones, and tasks
 * finished here today (`kept`), which the hub's open lists no longer carry.
 * @param {(TaskItem[]|undefined)[]} lists lowest priority first
 */
export function mergeTasks(lists) {
  /** @type {Map<string, TaskItem>} */
  const out = new Map();
  for (const list of lists) for (const t of list ?? []) out.set(t.ref, t);
  return [...out.values()];
}
