/**
 * Registered projects and the sidebar's project ordering.
 *
 * A project is a folder on a host. Threads already group by
 * `(host, workspace_path)`; registering the folder with the daemon adds a
 * name, a "date added" and a sidebar row before the first thread exists.
 * Sorting and the manual order are a per-device preference, like T3 Code's.
 */
import { useMemo, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { startCapacitySync } from "@/features/autoMachine/capacityStore";
import { chooseByRoom } from "@/features/autoMachine/choose";
import type {
  ClientRequest,
  DirectoryListing,
  HostId,
  Project,
  ProjectSource,
  ResponseBody,
  ThreadSummary,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { type ProjectGroup, projectKey, projectName } from "@/lib/grouping";
import { i18n } from "@/lib/i18n";
import { shelfRows } from "@/lib/inbox";
import {
  type AppState,
  store as appStore,
  getState,
  machineRef,
  type NewThreadPlace,
  onMachineReady,
  onThreadStarted,
  openNewChat,
  openNewThreadOn,
  pushToast,
  type StartedThread,
  sliceFor,
  useApp,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey, scopedHostId, splitThreadId } from "@/lib/store/machines";
import { isRetired, onOwnerRetired, pageOwner } from "@/lib/store/pageOwner";
import { storedSetting } from "@/lib/storedSetting";

export type ProjectSort = "activity" | "added" | "name" | "manual";
export type ThreadSort = "activity" | "name";

/** Every project order, in menu order; the sidebar words them (`sidebar:projects.projectSort.*`). */
export const PROJECT_SORTS: readonly ProjectSort[] = ["activity", "added", "name", "manual"];

/** Every thread order, in menu order (`sidebar:projects.threadSort.*`). */
export const THREAD_SORTS: readonly ThreadSort[] = ["activity", "name"];

export type Prefs = { projectSort: ProjectSort; threadSort: ThreadSort; order: string[] };

/** One computer's registered projects, by its daemon's own host ids. */
export type MachineProjects = {
  projects: Project[];
  loaded: boolean;
  /** The last list request failed, so `projects` may be stale or empty. */
  failed: boolean;
  /** The host the last list request (answered or failed) was for. */
  host: HostId | null;
  /**
   * That host's home folder, for expanding a `~` path exactly as its daemon
   * does. Null until the daemon has answered; another host starts over.
   */
  home: string | null;
};

export type ProjectsState = {
  /** The computer in front's projects (what the draft and dialogs use). */
  projects: Project[];
  loaded: boolean;
  /** The last list request failed, so `projects` may be stale or empty. */
  failed?: boolean;
  /** The host the last list request (answered or failed) was for. */
  listedHost?: HostId | null;
  /**
   * The computer in front's home folder, for expanding a `~` path exactly as
   * the daemon does. Null until the daemon has answered.
   */
  home: string | null;
  prefs: Prefs;
  /**
   * Every connected computer's projects (ADR-134), kept while it stays
   * connected: one list per computer, read once when it connects, so
   * bringing another one to the front reads nothing again.
   */
  byMachine: Record<MachineKey, MachineProjects>;
};

const PREFS_KEY = "rein.sidebar.projects";
const DEFAULT_PREFS: Prefs = { projectSort: "activity", threadSort: "activity", order: [] };

function loadPrefs(): Prefs {
  try {
    const raw = window.localStorage.getItem(PREFS_KEY);
    if (!raw) return DEFAULT_PREFS;
    const parsed = JSON.parse(raw) as Partial<Prefs>;
    return {
      projectSort:
        parsed.projectSort && PROJECT_SORTS.includes(parsed.projectSort)
          ? parsed.projectSort
          : DEFAULT_PREFS.projectSort,
      threadSort:
        parsed.threadSort && THREAD_SORTS.includes(parsed.threadSort)
          ? parsed.threadSort
          : DEFAULT_PREFS.threadSort,
      order: Array.isArray(parsed.order)
        ? parsed.order.filter((key): key is string => typeof key === "string")
        : [],
    };
  } catch {
    return DEFAULT_PREFS;
  }
}

const NO_PROJECTS: MachineProjects = {
  projects: [],
  loaded: false,
  failed: false,
  host: null,
  home: null,
};

let byMachine: Record<MachineKey, MachineProjects> = {};
/** Whose each list is (`pageOwner.ts`): another computer can come to have the key. */
const listOwners = new Map<MachineKey, string>();
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

// The sidebar's sorts and order: another tab's change is kept, and reaches
// this one (`storedSetting`).
const storedPrefs = storedSetting<Prefs>({
  key: PREFS_KEY,
  read: () => (typeof window === "undefined" ? DEFAULT_PREFS : loadPrefs()),
  write: (value) => window.localStorage.setItem(PREFS_KEY, JSON.stringify(value)),
  onChange: () => {
    prefs = storedPrefs.get();
    emit();
  },
});
let prefs: Prefs = storedPrefs.get();

/**
 * The computer whose list the front view shows: the one in front, or this
 * device's own way in before any is (boot, tests).
 */
function frontKey(): MachineKey {
  try {
    return getState().focus ?? LOCAL_MACHINE;
  } catch {
    return LOCAL_MACHINE;
  }
}

/** Hears the app store too, so the front view follows the computer in front. */
function subscribeApp(listener: () => void): () => void {
  try {
    return appStore.subscribe(listener);
  } catch {
    // A test that replaces the app store has no front to follow.
    return () => undefined;
  }
}

let cachedView: {
  by: Record<MachineKey, MachineProjects>;
  prefs: Prefs;
  key: MachineKey;
  view: ProjectsState;
} | null = null;

function view(): ProjectsState {
  const key = frontKey();
  if (cachedView?.by === byMachine && cachedView.prefs === prefs && cachedView.key === key) {
    return cachedView.view;
  }
  const entry = byMachine[key] ?? NO_PROJECTS;
  const next: ProjectsState = {
    projects: entry.projects,
    loaded: entry.loaded,
    failed: entry.failed,
    listedHost: entry.host,
    home: entry.home,
    prefs,
    byMachine,
  };
  cachedView = { by: byMachine, prefs, key, view: next };
  return next;
}

function setMachine(key: MachineKey, patch: Partial<MachineProjects>): void {
  byMachine = { ...byMachine, [key]: { ...(byMachine[key] ?? NO_PROJECTS), ...patch } };
  emit();
}

/**
 * Applies a change this device just made or heard of (an add, a finished
 * clone, a rename, a removal) to computer `key`'s list. A list asked before
 * the change may answer without it: that answer is superseded and the list
 * asked again, so a slow snapshot never erases the change.
 */
function changeProjects(key: MachineKey, change: (projects: Project[]) => Project[]): void {
  setMachine(key, { projects: change(byMachine[key]?.projects ?? []) });
  if (loading.has(key)) void loadProjects(key, { force: true });
}

function setPrefs(patch: Partial<Prefs>): void {
  // Starts from what is stored now, so another tab's order or sort stays.
  // A refused write still applies for this session.
  storedPrefs.update((latest) => ({ ...latest, ...patch }));
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  const app = subscribeApp(listener);
  return () => {
    listeners.delete(listener);
    app();
  };
}

export function useProjects<T>(selector: (value: ProjectsState) => T): T {
  return useSyncExternalStore(
    subscribe,
    () => selector(view()),
    () => selector(view()),
  );
}

export function getProjectsState(): ProjectsState {
  return view();
}

/** Test hook: every computer's list is forgotten. */
export function resetProjectsForTests(): void {
  byMachine = {};
  cachedView = null;
  loading.clear();
  generations.clear();
  connections.clear();
  for (const key of [...retries.keys()]) cancelRetry(key);
  emit();
}

type ProjectRequest = Extract<
  ClientRequest,
  {
    type:
      | "list_projects"
      | "add_project"
      | "rename_project"
      | "remove_project"
      | "browse_directories";
  }
>;

/**
 * Sends a request to computer `key`, which every caller captured when its
 * action started (ADR-134), on that computer's own client.
 */
async function send(request: ProjectRequest, key: MachineKey): Promise<ResponseBody> {
  const ref = machineRef(key);
  // i18n-ignore-next-line: only reached for a computer that left between the click and the send
  if (!ref) throw new Error("That computer is no longer connected.");
  return (await ref.client.request(request as never)) as unknown as ResponseBody;
}

/** The daemon's own host on computer `key`, once it said hello. */
function projectHost(key: MachineKey): HostId | null {
  const state = getState();
  if (key === frontKey()) return state.localHostId;
  return state.elsewhere[key]?.localHostId ?? null;
}

function toastError(title: string, error: unknown, fallback: string): void {
  const proto = toProtoError(error);
  pushToast({
    title,
    description: `${proto.message}${proto.hint ? ` ${proto.hint}` : ` ${fallback}`}`,
    variant: "error",
  });
}

/**
 * Each computer's latest list request: a later one (a new connection, a
 * change the daemon just made, the computer leaving) supersedes it, and a
 * superseded answer is dropped, so a slow reply never overwrites a newer
 * list or another computer's (ADR-134).
 */
const loading = new Map<
  MachineKey,
  { host: HostId; connection: number; generation: number; done: Promise<void> }
>();
/** How many list requests each computer has had, for telling the latest apart. */
const generations = new Map<MachineKey, number>();
/** Each computer's handshakes since it connected here (`onMachineReady`). */
const connections = new Map<MachineKey, number>();
/** A retry waiting after a failed list, per computer. */
const retries = new Map<MachineKey, { timer: ReturnType<typeof setTimeout>; attempt: number }>();

/** How long a failed list waits before it is asked again, attempt by attempt. */
export const PROJECT_RETRY_MS: readonly number[] = [2_000, 10_000];

function nextGeneration(key: MachineKey): number {
  const next = (generations.get(key) ?? 0) + 1;
  generations.set(key, next);
  return next;
}

function cancelRetry(key: MachineKey): void {
  const retry = retries.get(key);
  if (retry) clearTimeout(retry.timer);
  retries.delete(key);
}

/**
 * Loads computer `key`'s registered projects (the one in front by default).
 * Quiet on failure: threads still group, and the list is asked again a
 * couple of times and on the next connection. A request already in flight
 * for the same connection and host is joined; `force` (a change the daemon
 * just made) asks again and drops the answer in flight.
 */
export function loadProjects(
  key: MachineKey = frontKey(),
  { force = false }: { force?: boolean } = {},
): Promise<void> {
  const host = projectHost(key);
  if (!host) return Promise.resolve();
  const connection = connections.get(key) ?? 0;
  const running = loading.get(key);
  if (!force && running?.host === host && running.connection === connection) return running.done;
  const generation = nextGeneration(key);
  const done = readProjects(key, host, generation).finally(() => {
    if (loading.get(key)?.generation === generation) loading.delete(key);
  });
  loading.set(key, { host, connection, generation, done });
  return done;
}

/** Whether a list answer for `key` on `host` still says something now. */
function current(key: MachineKey, host: HostId, generation: number): boolean {
  return generations.get(key) === generation && projectHost(key) === host;
}

async function readProjects(key: MachineKey, host: HostId, generation: number): Promise<void> {
  listOwners.set(key, pageOwner(key));
  // Another host on the same key (a new pairing, another daemon) starts over.
  const known = byMachine[key];
  const sameHost = known?.host === host;
  try {
    const response = await send({ type: "list_projects", host }, key);
    // A newer request, or a daemon this computer has since left, wins.
    if (!current(key, host, generation)) return;
    if (response.type === "projects") {
      cancelRetry(key);
      setMachine(key, {
        projects: response.projects,
        loaded: true,
        failed: false,
        host,
        home: sameHost ? (byMachine[key]?.home ?? null) : null,
      });
    }
  } catch {
    if (!current(key, host, generation)) return;
    setMachine(key, {
      ...(sameHost ? {} : { projects: [], home: null }),
      loaded: true,
      failed: true,
      host,
    });
    scheduleRetry(key, host);
  }
  // The home folder is only needed to expand a typed `~` path, so it is read
  // once per computer and host (the same answer that daemon expands with).
  // A failure leaves it unknown rather than guessing: a worktree option that
  // cannot be checked is not offered.
  if ((byMachine[key]?.home ?? null) === null) {
    try {
      const response = await send({ type: "browse_directories", host, path: null }, key);
      // Another daemon's home folder would expand `~` wrongly here.
      if (!current(key, host, generation) || byMachine[key]?.host !== host) return;
      if (response.type === "directories") setMachine(key, { home: response.listing.home });
    } catch {
      // Leave it unknown; the next load tries again.
    }
  }
}

/** A failed list is asked again after a pause, a bounded number of times. */
function scheduleRetry(key: MachineKey, host: HostId): void {
  const attempt = (retries.get(key)?.attempt ?? 0) + 1;
  cancelRetry(key);
  const delay = PROJECT_RETRY_MS[attempt - 1];
  if (delay === undefined) return;
  const connection = connections.get(key) ?? 0;
  const timer = setTimeout(() => {
    // A new connection has read the list (or will) on its own.
    if ((connections.get(key) ?? 0) !== connection || projectHost(key) !== host) return;
    retries.set(key, { timer, attempt });
    void loadProjects(key, { force: true });
  }, delay);
  retries.set(key, { timer, attempt });
}

// The computer was removed, its pairing replaced or the account left: the next one
// with the same key and host name starts without its projects.
onOwnerRetired(() => {
  const gone = [...listOwners].flatMap(([key, owner]) => (isRetired(owner) ? [key] : []));
  for (const key of gone) {
    listOwners.delete(key);
    nextGeneration(key);
    loading.delete(key);
    cancelRetry(key);
  }
  if (!gone.some((key) => key in byMachine)) return;
  byMachine = Object.fromEntries(Object.entries(byMachine).filter(([key]) => !gone.includes(key)));
  emit();
});

let syncing: (() => void) | null = null;
let syncedFrom: { focus: MachineKey | null; elsewhere: unknown } | null = null;

/**
 * Keeps every connected computer's projects loaded (ADR-134): each list is
 * read once per connection (each handshake, `onMachineReady`), asked again
 * after a failure, and forgotten when the computer is no longer connected.
 * Bringing a computer to the front reads nothing.
 */
export function ensureProjectSync(): void {
  if (syncing) return;
  const app = subscribeApp(syncProjects);
  let ready: () => void = () => undefined;
  let started: () => void = () => undefined;
  let capacities: () => void = () => undefined;
  try {
    ready = onMachineReady((key) => {
      connections.set(key, (connections.get(key) ?? 0) + 1);
      cancelRetry(key);
      void loadProjects(key);
    });
    started = onThreadStarted(rememberStartedThread);
    capacities = startCapacitySync();
  } catch {
    // A test that replaces the app store has no handshakes to hear.
  }
  syncing = () => {
    app();
    ready();
    started();
    capacities();
  };
  // Computers that said hello before this started are read now.
  for (const key of projectMachines(getState())) {
    if (projectHost(key) && !byMachine[key] && !loading.has(key)) void loadProjects(key);
  }
  syncProjects();
}

/** Test hook: stops following the app store. */
export function stopProjectSyncForTests(): void {
  syncing?.();
  syncing = null;
  syncedFrom = null;
  for (const key of [...retries.keys()]) cancelRetry(key);
}

function syncProjects(): void {
  const state = getState();
  // Most app updates (a streamed message, a typing tick) change none of this.
  if (syncedFrom?.focus === state.focus && syncedFrom.elsewhere === state.elsewhere) return;
  syncedFrom = { focus: state.focus, elsewhere: state.elsewhere };
  const keys = new Set<MachineKey>(projectMachines(state));
  const gone = [...new Set([...Object.keys(byMachine), ...connections.keys()])].filter(
    (key) => !keys.has(key),
  );
  if (gone.length === 0) return;
  for (const key of gone) {
    // An answer still on its way for it is dropped.
    nextGeneration(key);
    loading.delete(key);
    connections.delete(key);
    cancelRetry(key);
  }
  const before = byMachine;
  byMachine = Object.fromEntries(Object.entries(byMachine).filter(([key]) => keys.has(key)));
  if (Object.keys(byMachine).length !== Object.keys(before).length) emit();
}

/**
 * Puts a project the daemon just registered (an add, a finished clone) in
 * its own computer's list: `key`, the computer the add or clone ran on,
 * never whichever is in front when it ends (ADR-134).
 */
export function rememberProject(project: Project, key: MachineKey): void {
  changeProjects(key, (list) => [...list.filter((entry) => entry.id !== project.id), project]);
}

/** Adds a project on computer `key` (the one in front by default). */
export async function addProject(
  source: ProjectSource,
  name?: string,
  key: MachineKey = frontKey(),
): Promise<{ project: Project } | { error: string }> {
  const host = projectHost(key);
  if (!host) return { error: i18n.t("sidebar:projects.noHost") };
  try {
    const response = await send(
      {
        type: "add_project",
        host,
        source,
        name: name?.trim() ? name.trim() : null,
      },
      key,
    );
    // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
    if (response.type !== "project") throw new Error(`Unexpected answer \`${response.type}\`.`);
    const project = response.project;
    rememberProject(project, key);
    return { project };
  } catch (error) {
    const proto = toProtoError(error);
    return { error: proto.hint ? `${proto.message}. ${proto.hint}` : proto.message };
  }
}

export async function renameProject(
  projectId: string,
  name: string,
  key: MachineKey = frontKey(),
): Promise<boolean> {
  const host = projectHost(key);
  if (!host) return false;
  try {
    const response = await send({ type: "rename_project", host, project_id: projectId, name }, key);
    if (response.type !== "project") return false;
    const project = response.project;
    changeProjects(key, (list) => list.map((entry) => (entry.id === project.id ? project : entry)));
    return true;
  } catch (error) {
    toastError(
      i18n.t("sidebar:projects.toasts.renameFailed"),
      error,
      i18n.t("sidebar:projects.toasts.tryAgain"),
    );
    return false;
  }
}

export async function removeProject(
  projectId: string,
  key: MachineKey = frontKey(),
): Promise<boolean> {
  const host = projectHost(key);
  if (!host) return false;
  try {
    await send({ type: "remove_project", host, project_id: projectId }, key);
    changeProjects(key, (list) => list.filter((entry) => entry.id !== projectId));
    return true;
  } catch (error) {
    toastError(
      i18n.t("sidebar:projects.toasts.removeFailed"),
      error,
      i18n.t("sidebar:projects.toasts.tryAgain"),
    );
    return false;
  }
}

/** Renames the project on every computer it is registered on. */
export async function renameGroup(group: SidebarProject, name: string): Promise<boolean> {
  const results = await Promise.all(
    group.members
      .filter((member) => member.project !== null)
      .map((member) =>
        member.project ? renameProject(member.project.id, name, member.machine) : false,
      ),
  );
  return results.every(Boolean);
}

/**
 * Removes the project from every computer it is registered on; returns the
 * ones removed, so Undo can add each back where it was.
 */
export async function removeGroup(group: SidebarProject): Promise<ProjectMember[]> {
  const registered = group.members.filter((member) => member.project !== null);
  const removed = await Promise.all(
    registered.map(async (member) =>
      member.project && (await removeProject(member.project.id, member.machine)) ? member : null,
    ),
  );
  return removed.filter((member): member is ProjectMember => member !== null);
}

/** Adds back what `removeGroup` removed, each on its own computer. */
export function restoreMembers(members: readonly ProjectMember[]): void {
  for (const member of members) {
    if (!member.project) continue;
    void addProject(
      { type: "existing", path: member.project.path },
      member.project.name,
      member.machine,
    );
  }
}

/** Lists the folders at `path` on computer `key` (the one in front by default). */
export async function browseDirectories(
  path: string | null,
  key: MachineKey = frontKey(),
): Promise<{ listing: DirectoryListing } | { error: string }> {
  const host = projectHost(key);
  if (!host) return { error: i18n.t("sidebar:projects.noHost") };
  try {
    const response = await send({ type: "browse_directories", host, path }, key);
    // i18n-ignore-next-line: a reply of the wrong type is a daemon bug, not a state to word
    if (response.type !== "directories") throw new Error(`Unexpected answer \`${response.type}\`.`);
    return { listing: response.listing };
  } catch (error) {
    const proto = toProtoError(error);
    return { error: proto.hint ? `${proto.message}. ${proto.hint}` : proto.message };
  }
}

export function setProjectSort(projectSort: ProjectSort): void {
  setPrefs({ projectSort });
}

export function setThreadSort(threadSort: ThreadSort): void {
  setPrefs({ threadSort });
}

/** Moves one project before another (or to the end) and switches to Manual. */
export function moveProject(keys: string[], moved: string, before: string | null): void {
  const order = keys.filter((key) => key !== moved);
  const index = before ? order.indexOf(before) : -1;
  if (index < 0) order.push(moved);
  else order.splice(index, 0, moved);
  setPrefs({ order, projectSort: "manual" });
}

// ---------------------------------------------------------------------------
// Sidebar groups
// ---------------------------------------------------------------------------

/**
 * Whether a folder is closed. A folder closed before projects were grouped
 * across computers was kept under its host-and-folder key, which still counts.
 */
export function isFolderClosed(
  closed: Readonly<Record<string, boolean>>,
  group: Pick<SidebarProject, "key" | "legacyKeys">,
): boolean {
  if (closed[group.key] !== undefined) return closed[group.key] === true;
  return group.legacyKeys.some((key) => closed[key] === true);
}

/**
 * The rows the folders show, folder by folder: a closed folder shows only the
 * open thread, which T3 keeps visible (`routeThreadOnly`) so the person never
 * loses it. Next and Previous thread walk these in place of the Active list.
 */
export function folderRows(
  groups: readonly SidebarProject[],
  closed: Readonly<Record<string, boolean>>,
  selectedId: string | null,
): ThreadSummary[][] {
  return groups.map((group) =>
    shelfRows(group.threads, !isFolderClosed(closed, group), selectedId),
  );
}

/**
 * One folder of a project on one computer (ADR-134). A project the same
 * repository makes on several computers has one member on each.
 */
export type ProjectMember = {
  /** Its computer; the one in front for a plain host id. */
  machine: MachineKey;
  /** The host as the merged list names it (scoped for a computer not in front). */
  host: string;
  /** The daemon's own host id on that computer. */
  ownHost: string;
  /** The folder on that host. */
  path: string;
  /** The registered project, when that computer's daemon has one for this folder. */
  project: Project | null;
  /** Its latest thread activity, else when it was added (ms since epoch). */
  lastActivity: number;
};

export type SidebarProject = ProjectGroup & {
  /**
   * A registered project of the group (its most recently used member's when
   * that one is registered), for its name, rename and remove.
   */
  project: Project | null;
  /** Every computer's chats: threads with no project, in one folder. */
  chat?: boolean;
  /** The folder's latest activity across all its threads, for activity sorting. */
  lastActivity: number;
  /**
   * Whether the project has any thread at all, in any section. A kept folder
   * with none Active may still have pinned, snoozed or settled threads, so it
   * reads "No active threads" rather than "No threads yet".
   */
  hasThreads: boolean;
  /** Its folder on each computer, most recently used first. */
  members: ProjectMember[];
  /**
   * The host-and-folder keys its members had before projects were grouped
   * across computers, so a folder closed or ordered then keeps that.
   */
  legacyKeys: string[];
};

/** The folder a project group's "New thread here" starts in. */
export function folderOf(group: SidebarProject): string {
  return group.members[0]?.path ?? group.threads[0]?.workspace_path ?? "";
}

/** A Windows verbatim path (`\\?\C:\...`, `\\?\UNC\server\...`) in its plain form. */
function plainPath(path: string): string {
  return path.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\/, "");
}

/**
 * `~/code/api` for display when the path is under the host user's home. A
 * Windows path matches its home with either separator and in any case
 * (`C:\Users\Me` is `c:/users/me`), and keeps its own separators after `~`.
 */
export function shortPath(path: string, home?: string | null): string {
  path = plainPath(path);
  if (home) {
    const root = plainPath(home).replace(/(?<=.)[\\/]+$/, "");
    const windows = /^[a-z]:([\\/]|$)/i.test(root) || root.includes("\\");
    const comparable = (value: string) => {
      const slashed = value.replace(/\\/g, "/");
      return windows ? slashed.toLowerCase() : slashed;
    };
    const at = comparable(path);
    const under = comparable(root);
    if (at === under || at.startsWith(`${under}/`)) return `~${path.slice(root.length)}`;
  }
  const match = /^\/(?:home|Users)\/[^/]+(\/.*)?$/.exec(path);
  return match ? `~${match[1] ?? ""}` : path;
}

/** A computer's registered projects as the grouping reads them. */
export type PlacedProjects = {
  machine: MachineKey;
  projects: readonly Project[];
  home: string | null;
};

/**
 * Every connected computer's lists, the one in front first, for
 * `sidebarProjects`. A computer no longer connected is left out.
 */
export function placedProjects(
  lists: Record<MachineKey, MachineProjects>,
  connected: readonly MachineKey[],
): PlacedProjects[] {
  return connected.flatMap((machine) => {
    const entry = lists[machine];
    return entry ? [{ machine, projects: entry.projects, home: entry.home }] : [];
  });
}

/** The key every computer's chats share. */
const CHATS_GROUP = "chats";

/**
 * Which project a folder belongs to across computers (ADR-134): the
 * repository its registered project names (`repo`, from its git remote), else
 * its path under the home folder, so `~/code/notes` on two computers is one
 * project and two unrelated folders that share a name are not.
 */
function identityOf(path: string, project: Project | null, home: string | null): string {
  if (project?.repo) return `repo:${project.repo}`;
  const portable = shortPath(path, home).replace(/\\/g, "/").replace(/\/+$/, "");
  return `path:${portable || "/"}`;
}

/** A registered project by its merged-list host and folder (`projectKey`). */
type Registered = Map<string, { machine: MachineKey; project: Project; host: string }>;

/**
 * How folders map to projects across computers (ADR-134), the same whatever
 * order the computers and their lists come in. A registered folder is its
 * repository's (`repo`), else its place under home. A folder with no
 * repository the client knows of (not registered, or no remote): at the same place under
 * home as registered checkouts of exactly one repository, it is that
 * repository's (the same clone on another computer); where checkouts of
 * different repositories share that place, it stays a folder of its own.
 */
function projectIdentities(
  placed: readonly PlacedProjects[],
  front: MachineKey,
): {
  registered: Registered;
  identityFor: (path: string, project: Project | null, machine: MachineKey) => string;
} {
  const homes = new Map<MachineKey, string | null>();
  const registered: Registered = new Map();
  for (const list of placed) {
    homes.set(list.machine, list.home);
    for (const project of list.projects) {
      const host = list.machine === front ? project.host : scopedHostId(list.machine, project.host);
      registered.set(projectKey({ host, workspace_path: project.path }), {
        machine: list.machine,
        project,
        host,
      });
    }
  }
  const reposAt = new Map<string, Set<string>>();
  for (const { machine, project } of registered.values()) {
    if (!project.repo) continue;
    const at = identityOf(project.path, null, homes.get(machine) ?? null);
    const repos = reposAt.get(at) ?? new Set<string>();
    repos.add(project.repo);
    reposAt.set(at, repos);
  }
  const identityFor = (path: string, project: Project | null, machine: MachineKey) => {
    const own = identityOf(path, project, homes.get(machine) ?? null);
    if (project?.repo) return own;
    const repos = reposAt.get(own);
    return repos?.size === 1 ? `repo:${[...repos][0]}` : own;
  };
  return { registered, identityFor };
}

/**
 * Builds the sidebar's project folders (grouping by project, T3's "boring
 * sidebar") across every connected computer (ADR-134): every folder with an
 * Active thread, plus every registered project, with the same repository on
 * several computers as one folder. A registered project keeps its folder (its
 * menu and "New thread here") even when none of its threads is Active, for
 * example when its only thread is pinned above the folders or settled below
 * them: T3 keeps a folder for a project it is told to keep, and rein keeps
 * the ones the person added. `visible` comes already in section order (Active
 * by the last send, as T3's folders list it), which a folder keeps unless
 * threads are sorted by name.
 *
 * Threads and hosts are named as the merged list names them: the computer in
 * front's under their own ids, every other computer's scoped (ADR-115).
 * `projects` alone (no `placed`) is the computer in front's list.
 */
export function sidebarProjects(input: {
  visible: ThreadSummary[];
  all: ThreadSummary[];
  projects?: Project[];
  placed?: readonly PlacedProjects[];
  /** The computer in front, which owns every plain id. */
  front?: MachineKey | null;
  prefs: Prefs;
}): SidebarProject[] {
  const { visible, all, prefs } = input;
  const front = input.front ?? LOCAL_MACHINE;
  const placed = input.placed ?? [{ machine: front, projects: input.projects ?? [], home: null }];
  const { registered, identityFor } = projectIdentities(placed, front);
  const activity = new Map<string, number>();
  for (const thread of all) {
    const key = projectKey(thread);
    const at = Date.parse(thread.last_activity) || 0;
    activity.set(key, Math.max(activity.get(key) ?? 0, at));
  }

  const groups = new Map<string, SidebarProject>();
  const membersOf = new Map<string, Map<string, ProjectMember>>();
  const join = (
    identity: string,
    legacy: string,
    member: Omit<ProjectMember, "lastActivity">,
    chat: boolean,
  ): SidebarProject => {
    let group = groups.get(identity);
    if (!group) {
      group = {
        key: identity,
        name: "",
        ...(chat ? { chat: true } : {}),
        host: member.host,
        threads: [],
        project: null,
        lastActivity: 0,
        hasThreads: false,
        members: [],
        legacyKeys: [],
      };
      groups.set(identity, group);
      membersOf.set(identity, new Map());
    }
    const members = membersOf.get(identity) as Map<string, ProjectMember>;
    if (!members.has(legacy)) {
      const at =
        activity.get(legacy) ?? (member.project ? Date.parse(member.project.created_at) || 0 : 0);
      members.set(legacy, { ...member, lastActivity: at });
      group.legacyKeys.push(legacy);
    }
    return group;
  };
  const machineOfHost = (host: string): MachineKey => splitThreadId(host).machine ?? front;

  for (const thread of visible) {
    const legacy = projectKey(thread);
    const machine = machineOfHost(thread.host);
    const path = thread.project_path ?? thread.workspace_path;
    const known = registered.get(legacy);
    const project = thread.chat ? null : (known?.project ?? null);
    const identity = thread.chat ? CHATS_GROUP : identityFor(path, project, machine);
    const group = join(
      identity,
      legacy,
      {
        machine,
        host: thread.host,
        ownHost: splitThreadId(thread.host).threadId,
        path,
        project,
      },
      thread.chat === true,
    );
    group.threads.push(thread);
  }
  for (const [legacy, { machine, project, host }] of registered) {
    join(
      identityFor(project.path, project, machine),
      legacy,
      { machine, host, ownHost: project.host, path: project.path, project },
      false,
    );
  }

  for (const group of groups.values()) {
    const members = [...(membersOf.get(group.key)?.values() ?? [])].sort(
      (left, right) =>
        right.lastActivity - left.lastActivity ||
        Number(right.machine === front) - Number(left.machine === front),
    );
    group.members = members;
    const lead = members[0];
    const named = members.find((member) => member.project !== null);
    group.host = lead?.host ?? group.host;
    group.project = lead?.project ?? named?.project ?? null;
    group.name = group.chat
      ? i18n.t("sidebar:chats.title")
      : (named?.project?.name ?? projectName(lead?.path ?? ""));
    group.lastActivity = Math.max(0, ...members.map((member) => member.lastActivity));
    group.hasThreads =
      group.threads.length > 0 || group.legacyKeys.some((key) => activity.has(key));
  }

  const byName = (left: SidebarProject, right: SidebarProject) =>
    left.name.localeCompare(right.name, undefined, { sensitivity: "base" });
  const byActivity = (left: SidebarProject, right: SidebarProject) =>
    right.lastActivity - left.lastActivity || byName(left, right);
  const added = (group: SidebarProject) => {
    const dates = group.members.flatMap((member) =>
      member.project ? [Date.parse(member.project.created_at) || 0] : [],
    );
    return dates.length > 0 ? Math.max(...dates) : group.lastActivity;
  };

  const list = [...groups.values()];
  if (prefs.threadSort === "name") {
    for (const group of list) {
      group.threads.sort((left, right) =>
        left.title.localeCompare(right.title, undefined, { sensitivity: "base" }),
      );
    }
  }
  switch (prefs.projectSort) {
    case "name":
      return list.sort(byName);
    case "added":
      return list.sort((left, right) => added(right) - added(left) || byName(left, right));
    case "manual": {
      const rank = new Map(prefs.order.map((key, index) => [key, index]));
      // A folder ordered before projects were grouped keeps its place by
      // any of its members' old keys.
      const rankOf = (group: SidebarProject) => {
        const own = rank.get(group.key);
        if (own !== undefined) return own;
        const old = group.legacyKeys.flatMap((key) => {
          const at = rank.get(key);
          return at === undefined ? [] : [at];
        });
        return old.length > 0 ? Math.min(...old) : undefined;
      };
      return list.sort((left, right) => {
        const a = rankOf(left);
        const b = rankOf(right);
        if (a !== undefined && b !== undefined) return a - b;
        if (a !== undefined) return -1;
        if (b !== undefined) return 1;
        return byActivity(left, right);
      });
    }
    default:
      return list.sort(byActivity);
  }
}

// ---------------------------------------------------------------------------
// Where a project's new thread starts (ADR-134)
// ---------------------------------------------------------------------------

const PROJECT_MACHINE_KEY = "rein.projects.machine";

function readProjectMachines(): Record<string, MachineKey> {
  try {
    const raw = window.localStorage.getItem(PROJECT_MACHINE_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    return Object.fromEntries(
      Object.entries(parsed as Record<string, unknown>).filter(
        (entry): entry is [string, string] => typeof entry[1] === "string",
      ),
    );
  } catch {
    return {};
  }
}

/** Remembers the computer a project's last new thread was started on, on this device. */
export function rememberProjectMachine(projectKey: string, machine: MachineKey): void {
  const record = readProjectMachines();
  if (record[projectKey] === machine) return;
  record[projectKey] = machine;
  try {
    window.localStorage.setItem(PROJECT_MACHINE_KEY, JSON.stringify(record));
  } catch {
    // The next new thread asks the usual way.
  }
}

/**
 * The key of the project folder `path` on computer `machine` (whose daemon
 * host is `ownHost`) belongs to now, as the sidebar groups it.
 */
export function projectKeyOn(machine: MachineKey, ownHost: HostId, path: string): string {
  const state = getState();
  const front = state.focus ?? LOCAL_MACHINE;
  const { registered, identityFor } = projectIdentities(
    placedProjects(byMachine, projectMachines(state)),
    front,
  );
  const host = machine === front ? ownHost : scopedHostId(machine, ownHost);
  const known = registered.get(projectKey({ host, workspace_path: path }));
  return identityFor(path, known?.project ?? null, machine);
}

/**
 * A thread started in a project: its computer is the one that project's
 * next new thread starts on, whichever way the draft was opened (the
 * sidebar, the chooser, the start screen, the draft's Computer choice).
 */
function rememberStartedThread(started: StartedThread): void {
  if (started.chat) return;
  const key = started.project ?? projectKeyOn(started.machine, started.host, started.workspace);
  rememberProjectMachine(key, started.machine);
}

/** The computer a project's new thread last started on, on this device. */
export function projectMachine(projectKey: string): MachineKey | null {
  return readProjectMachines()[projectKey] ?? null;
}

/**
 * The member a project's new thread starts in: the computer the last one
 * started on while it is online, else the only member that is online, else
 * the one in front, else the most recently used one that is online, else the
 * most recently used.
 */
export function newThreadMember(
  group: Pick<SidebarProject, "key" | "members">,
  online: (machine: MachineKey) => boolean,
  front: MachineKey | null,
  remembered: MachineKey | null = projectMachine(group.key),
): ProjectMember | null {
  const members = group.members;
  const live = members.filter((member) => online(member.machine));
  return (
    (remembered === null ? undefined : live.find((member) => member.machine === remembered)) ??
    (new Set(live.map((member) => member.machine)).size === 1 ? live[0] : undefined) ??
    live.find((member) => member.machine === front) ??
    live[0] ??
    members[0] ??
    null
  );
}

/**
 * Each computer a project's draft can move to, one folder per computer (its
 * most recently used there), for the draft's computer choice.
 */
export function placesOf(group: Pick<SidebarProject, "key" | "members">): NewThreadPlace[] {
  const seen = new Set<MachineKey>();
  const places: NewThreadPlace[] = [];
  for (const member of group.members) {
    if (seen.has(member.machine)) continue;
    seen.add(member.machine);
    places.push({ machine: member.machine, host: member.ownHost, workspace: member.path });
  }
  return places;
}

/**
 * The registered projects with no thread on any computer (ADR-134). The
 * ungrouped list shows every thread by itself, so these are the projects it
 * would otherwise never show; they get their own folder rows under it.
 */
export function idleProjects(groups: readonly SidebarProject[]): SidebarProject[] {
  return groups.filter((group) => !group.chat && !group.hasThreads && group.project !== null);
}

// ---------------------------------------------------------------------------
// The groups on screen
// ---------------------------------------------------------------------------

/** Every computer whose projects count now, the one in front first. */
export function projectMachines(state: Pick<AppState, "focus" | "elsewhere">): MachineKey[] {
  const front = state.focus ?? LOCAL_MACHINE;
  return [front, ...Object.keys(state.elsewhere).filter((key) => key !== front)];
}

/** The folders for `visible` and `all` (merged-list rows) from the stores as they stand. */
export function projectGroupsFor(
  state: Pick<AppState, "focus" | "elsewhere">,
  visible: ThreadSummary[],
  all: ThreadSummary[],
): SidebarProject[] {
  const projects = view();
  return sidebarProjects({
    visible,
    all,
    placed: placedProjects(projects.byMachine, projectMachines(state)),
    front: state.focus,
    prefs: projects.prefs,
  });
}

/**
 * The sidebar's folders across every connected computer (ADR-134), rebuilt
 * only when a list, the order or the computers change. Off (`enabled`
 * false) it builds nothing.
 */
export function useProjectGroups(
  visible: ThreadSummary[],
  all: ThreadSummary[],
  enabled: boolean,
): SidebarProject[] {
  const { i18n: translation } = useTranslation();
  const lists = useProjects((value) => value.byMachine);
  const order = useProjects((value) => value.prefs);
  const focus = useApp((state) => state.focus);
  const machines = useApp((state) => projectMachines(state).join("\u0000"));
  // The Chats group's name is translated when the groups are built, so a
  // language switch builds them again.
  const language = translation.language;
  return useMemo(
    () =>
      enabled && language
        ? sidebarProjects({
            visible,
            all,
            placed: placedProjects(lists, machines.split("\u0000")),
            front: focus,
            prefs: order,
          })
        : [],
    [enabled, language, visible, all, lists, machines, focus, order],
  );
}

/**
 * Whether any connected computer that said hello has not answered its
 * project list yet (ADR-134): "No projects yet" waits for every one.
 */
export function projectListsLoading(
  lists: Record<MachineKey, MachineProjects>,
  machines: readonly MachineKey[],
  hostOf: (machine: MachineKey) => HostId | null,
): boolean {
  return machines.some((machine) => {
    const host = hostOf(machine);
    if (host === null) return false;
    const entry = lists[machine];
    return !entry?.loaded || entry.host !== host;
  });
}

/** `projectListsLoading` for the connected computers as they stand. */
export function useProjectListsLoading(): boolean {
  const lists = useProjects((value) => value.byMachine);
  const hosts = useApp((state) =>
    projectMachines(state)
      .map((machine) => `${machine}\u0001${sliceFor(machine, state)?.localHostId ?? ""}`)
      .join("\u0000"),
  );
  return useMemo(() => {
    const byMachine = new Map(
      hosts
        .split("\u0000")
        .filter(Boolean)
        .map((entry) => {
          const [machine = "", host = ""] = entry.split("\u0001");
          return [machine, host || null] as const;
        }),
    );
    return projectListsLoading(
      lists,
      [...byMachine.keys()],
      (machine) => byMachine.get(machine) ?? null,
    );
  }, [lists, hosts]);
}

/** Whether any connected computer has a registered project. */
export function useAnyProject(): boolean {
  const lists = useProjects((value) => value.byMachine);
  const machines = useApp((state) => projectMachines(state).join("\u0000"));
  return useMemo(
    () => machines.split("\u0000").some((key) => (lists[key]?.projects.length ?? 0) > 0),
    [lists, machines],
  );
}

/**
 * Starts a new thread in a project, on the computer it belongs on
 * (`newThreadMember`, or the one with the most room while the person has
 * that choice made automatically, `chooseByRoom`): that computer comes to the front at once and the
 * draft offers the project's other computers. A chats folder starts a chat.
 */
export function startNewThreadIn(group: SidebarProject): void {
  if (group.chat) {
    openNewChat();
    return;
  }
  const state = getState();
  const online = (machine: MachineKey) => sliceFor(machine, state)?.connection.status === "online";
  const member = chooseByRoom(group.members, newThreadMember(group, online, state.focus), online);
  if (!member) return;
  openNewThreadOn(
    { machine: member.machine, host: member.ownHost, workspace: member.path },
    { places: placesOf(group), project: group.key },
  );
}

/**
 * Every connected computer's saved project names by merged-list host and
 * folder (`host\u0000path`), for a row's project label outside its folder.
 */
export function useProjectNames(): Map<string, string> {
  const lists = useProjects((value) => value.byMachine);
  const focus = useApp((state) => state.focus);
  const machines = useApp((state) => projectMachines(state).join("\u0000"));
  return useMemo(() => {
    const front = focus ?? LOCAL_MACHINE;
    const names = new Map<string, string>();
    for (const machine of machines.split("\u0000")) {
      for (const project of lists[machine]?.projects ?? []) {
        const host = machine === front ? project.host : scopedHostId(machine, project.host);
        names.set(`${host}\u0000${project.path}`, project.name);
      }
    }
    return names;
  }, [lists, focus, machines]);
}

/** Whether one computer's threads run on more than one of its hosts. */
export function manyHostsOnOneMachine(threads: readonly ThreadSummary[]): boolean {
  const hosts = new Map<string, string>();
  for (const thread of threads) {
    const { machine, threadId: host } = splitThreadId(thread.host);
    const key = machine ?? "";
    const seen = hosts.get(key);
    if (seen === undefined) hosts.set(key, host);
    else if (seen !== host) return true;
  }
  return false;
}
