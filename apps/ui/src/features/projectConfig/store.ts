/**
 * `rein.json` as the computer in front reports it (ADR-147): each folder's
 * file, whether it is approved, its overrides, and the action runs this view
 * has heard of.
 *
 * Every entry remembers the client it was read from. When another computer
 * comes to the front its entries no longer count (they name another
 * daemon's folders), so readers ask again rather than show them.
 *
 * Commands from the file only ever run after the person approved the exact
 * content they were shown: the review sends back the hash it displayed, and
 * the daemon refuses an approval or a run for content that changed since.
 */
import { useEffect, useSyncExternalStore } from "react";

import type {
  ProjectAction,
  ProjectActionRun,
  ProjectConfigDefaults,
  ProjectConfigOverrides,
  ProjectConfigView,
  ProtoError,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { onProjectActionFrame } from "@/lib/client/frames";
import { i18n } from "@/lib/i18n";
import {
  closeNewThread,
  collapsePreview,
  getClient,
  getState,
  openThread,
  setUi,
  useApp,
} from "@/lib/store/appStore";
import { dismissToast, pushToast, type ToastId } from "@/lib/toast";
import { showTerminal } from "../terminal/attachQueue";

export type ConfigEntry = {
  view: ProjectConfigView | null;
  loading: boolean;
  error: ProtoError | null;
  /** The client the entry was read from; another one makes it stale. */
  client: ReinClient;
};

export type Reviewing = { host: string; path: string; runAfter?: ProjectAction["name"] };

type State = {
  entries: Record<string, ConfigEntry>;
  runs: Record<string, ProjectActionRun & { client: ReinClient }>;
  defaults: { value: ProjectConfigDefaults; client: ReinClient } | null;
  reviewing: (Reviewing & { threadId: string | null }) | null;
};

let state: State = { entries: {}, runs: {}, defaults: null, reviewing: null };
const listeners = new Set<() => void>();

function set(patch: Partial<State> | ((current: State) => Partial<State>)): void {
  const next = typeof patch === "function" ? patch(state) : patch;
  state = { ...state, ...next };
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useProjectConfigState<T>(select: (state: State) => T): T {
  return useSyncExternalStore(subscribe, () => select(state));
}

export function getProjectConfigState(): State {
  return state;
}

export function configKey(host: string, path: string): string {
  return `${host}\u0000${path}`;
}

/** Whether the daemon in front reads `rein.json` at all. */
export function projectConfigSupported(client: ReinClient = getClient()): boolean {
  return client.projectConfig;
}

/** Bumped on every write to a key, so a read that a newer answer overtook is dropped. */
const written = new Map<string, number>();

function bump(key: string): number {
  const next = (written.get(key) ?? 0) + 1;
  written.set(key, next);
  return next;
}

function putEntry(host: string, path: string, entry: ConfigEntry): void {
  bump(configKey(host, path));
  set((current) => ({ entries: { ...current.entries, [configKey(host, path)]: entry } }));
}

function putView(view: ProjectConfigView, client: ReinClient, asked?: string): void {
  const entry = { view, loading: false, error: null, client };
  bump(configKey(view.host, view.path));
  if (asked) bump(configKey(view.host, asked));
  set((current) => {
    const entries = { ...current.entries, [configKey(view.host, view.path)]: entry };
    // The daemon answers with the canonical folder; keep the asked one too.
    if (asked && asked !== view.path) entries[configKey(view.host, asked)] = entry;
    return { entries };
  });
}

/** Reads in flight, per client and folder, so views asking together share one. */
const reading = new WeakMap<ReinClient, Map<string, Promise<void>>>();

/**
 * Reads `path`'s `rein.json` from the computer in front. What it showed
 * before stays while the read runs, so a menu does not flicker.
 */
export function loadProjectConfig(host: string, path: string): Promise<void> {
  const client = getClient();
  if (!client.projectConfig) return Promise.resolve();
  const key = configKey(host, path);
  let inFlight = reading.get(client);
  if (!inFlight) {
    inFlight = new Map();
    reading.set(client, inFlight);
  }
  const running = inFlight.get(key);
  if (running) return running;
  const flights = inFlight;
  const previous = state.entries[key];
  const kept = previous?.client === client ? previous.view : null;
  putEntry(host, path, { view: kept, loading: true, error: null, client });
  const mine = written.get(key);
  const read = (async () => {
    try {
      const reply = await client.request({ type: "get_project_config", host, path });
      // An approval or an override saved meanwhile answered with newer state.
      if (written.get(key) === mine) putView(reply.view, client, path);
    } catch (error) {
      if (written.get(key) === mine) {
        putEntry(host, path, { view: kept, loading: false, error: toProtoError(error), client });
      }
    } finally {
      flights.delete(key);
    }
  })();
  flights.set(key, read);
  return read;
}

/**
 * `path`'s entry when it was read from the computer in front. `null` while
 * the daemon cannot say (older, or offline).
 *
 * The file can appear, change or go at any time, so the entry is read again
 * whenever it may be stale: on first use, whenever `refreshKey` changes (the
 * thread showing it becomes active), and on every reconnect.
 */
export function useProjectConfig(
  host: string | null,
  path: string | null,
  refreshKey: string | null = null,
): ConfigEntry | null {
  const online = useApp((app) => app.connection.status === "online");
  const client = getClient();
  const supported = online && client.projectConfig;
  const entry = useProjectConfigState((current) =>
    host && path ? current.entries[configKey(host, path)] : undefined,
  );
  const current = entry && entry.client === client ? entry : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `client` and `refreshKey` are triggers
  useEffect(() => {
    if (supported && host && path) void loadProjectConfig(host, path);
  }, [supported, client, host, path, refreshKey]);
  return current;
}

function failure(error: unknown): void {
  const words = errorWords(toProtoError(error));
  pushToast({
    variant: "error",
    title: words.message,
    ...(words.hint ? { description: words.hint } : {}),
  });
}

/** Opens the review of `path`'s file; `runAfter` runs that action once approved. */
export function openReview(review: Reviewing, threadId: string | null = null): void {
  set({ reviewing: { ...review, threadId } });
}

export function closeReview(): void {
  set({ reviewing: null });
}

/**
 * Approves exactly the content `view` shows. A file that changed since is
 * refused by the daemon, and the review shows the new content instead.
 */
export async function approveProjectConfig(view: ProjectConfigView): Promise<boolean> {
  const client = getClient();
  if (!view.hash) return false;
  try {
    const reply = await client.request({
      type: "set_project_config_trust",
      host: view.host,
      path: view.path,
      hash: view.hash,
    });
    putView(reply.view, client);
    return true;
  } catch (error) {
    failure(error);
    void loadProjectConfig(view.host, view.path);
    return false;
  }
}

/** Withdraws this computer's approval of the project's file. */
export async function revokeProjectConfig(view: ProjectConfigView): Promise<void> {
  const client = getClient();
  try {
    const reply = await client.request({
      type: "set_project_config_trust",
      host: view.host,
      path: view.path,
      hash: null,
    });
    putView(reply.view, client);
  } catch (error) {
    failure(error);
  }
}

/** Replaces the project's overrides on its computer. */
export async function saveProjectOverrides(
  view: ProjectConfigView,
  overrides: ProjectConfigOverrides,
): Promise<boolean> {
  const client = getClient();
  try {
    const reply = await client.request({
      type: "set_project_config_overrides",
      host: view.host,
      path: view.path,
      overrides,
    });
    putView(reply.view, client);
    return true;
  } catch (error) {
    failure(error);
    return false;
  }
}

/** This computer's settings for every project, read once per computer. */
export function useProjectConfigDefaults(host: string | null): ProjectConfigDefaults | null {
  const online = useApp((app) => app.connection.status === "online");
  const client = getClient();
  const defaults = useProjectConfigState((current) => current.defaults);
  const current = defaults && defaults.client === client ? defaults.value : null;
  const missing = current === null;
  useEffect(() => {
    if (!online || !host || !missing || !client.projectConfig) return;
    void client
      .request({ type: "get_project_config_defaults", host })
      .then((reply) => set({ defaults: { value: reply.defaults, client } }))
      .catch(() => undefined);
  }, [online, host, missing, client]);
  return current;
}

export async function saveProjectConfigDefaults(
  host: string,
  defaults: ProjectConfigDefaults,
): Promise<void> {
  const client = getClient();
  try {
    const reply = await client.request({ type: "set_project_config_defaults", host, defaults });
    set({ defaults: { value: reply.defaults, client } });
    // Every resolved setting may have moved: read each folder again.
    for (const [key, entry] of Object.entries(state.entries)) {
      if (entry.client !== client) continue;
      const [entryHost, path] = key.split("\u0000");
      if (entryHost && path) void loadProjectConfig(entryHost, path);
    }
  } catch (error) {
    failure(error);
  }
}

function putRun(run: ProjectActionRun, client: ReinClient): void {
  set((current) => ({ runs: { ...current.runs, [run.run_id]: { ...run, client } } }));
}

/** This thread's runs on the computer in front, newest first. */
export function useThreadRuns(threadId: string): ProjectActionRun[] {
  const client = getClient();
  const runs = useProjectConfigState((current) => current.runs);
  return Object.values(runs)
    .filter((run) => run.client === client && run.thread_id === threadId)
    .sort((left, right) => right.started_at.localeCompare(left.started_at));
}

/** Reads the thread's recent runs again (a reconnect lost their frames). */
export async function loadThreadRuns(host: string, threadId: string): Promise<void> {
  const client = getClient();
  if (!client.projectConfig) return;
  try {
    const reply = await client.request({
      type: "list_project_action_runs",
      host,
      thread_id: threadId,
    });
    for (const run of reply.runs) putRun(run, client);
  } catch {
    // The menu still lists the actions; the runs just stay as they were.
  }
}

/**
 * Puts `threadId`'s terminal panel on screen to take a queued terminal: the
 * thread's own view, or the IDE showing that thread.
 *
 * - What fills the main area in their place gives way: a new-thread draft
 *   (its text stays saved), a right panel maximised over the conversation
 *   (back beside it), or a full-width preview (back in the panel).
 * - From anywhere else (Settings, which keeps the last selected thread but
 *   shows no panel, or another thread), the thread opens.
 */
function revealThreadPanel(threadId: string): void {
  const { ui } = getState();
  if (ui.newThreadOpen) closeNewThread();
  if (ui.panelMaximized) setUi({ panelMaximized: false });
  if (ui.previewExpanded) collapsePreview();
  const { route, selectedThreadId } = getState().ui;
  const shown =
    route.kind === "thread"
      ? route.threadId === threadId
      : route.kind === "ide" && selectedThreadId === threadId;
  if (!shown) openThread(threadId);
}

/**
 * Shows a run's terminal in its thread's terminal panel, revealing the panel
 * first; the panel opens and takes the terminal when it mounts.
 */
export function showRunOutput(run: ProjectActionRun): void {
  if (!run.terminal_id || !run.thread_id) return;
  revealThreadPanel(run.thread_id);
  showTerminal({ threadId: run.thread_id, terminalId: run.terminal_id, label: run.action });
}

/**
 * Runs `action` from the file `view` shows, in a new terminal in the thread's
 * workspace, and shows that terminal. An unapproved file opens the review
 * first and runs the action once it is approved.
 */
export async function runProjectAction(
  threadId: string,
  view: ProjectConfigView,
  action: ProjectAction,
): Promise<void> {
  if (view.trust !== "trusted" || !view.hash) {
    openReview({ host: view.host, path: view.path, runAfter: action.name }, threadId);
    return;
  }
  const client = getClient();
  try {
    const reply = await client.request({
      type: "run_project_action",
      host: view.host,
      path: view.path,
      thread_id: threadId,
      action: action.name,
      hash: view.hash,
      cols: 100,
      rows: 30,
    });
    putRun(reply.run, client);
    showRunOutput(reply.run);
  } catch (error) {
    const proto = toProtoError(error);
    // The file may have changed or its approval been withdrawn: read it again
    // and show the review only when that is what happened. A refusal for
    // anything else (a pairing without terminal access) keeps its own words.
    if (proto.code === "conflict" || proto.code === "forbidden") {
      await loadProjectConfig(view.host, view.path);
      const fresh = state.entries[configKey(view.host, view.path)];
      const now = fresh?.client === client ? fresh.view : null;
      if (now && (now.hash !== view.hash || now.trust !== view.trust)) {
        openReview({ host: view.host, path: view.path, runAfter: action.name }, threadId);
        return;
      }
    }
    failure(error);
  }
}

/** Words for why an automatic run failed, for its toast. */
export function failureTitle(run: ProjectActionRun): string {
  const name = run.action;
  if (run.skipped === "untrusted") {
    return run.trigger === "settle"
      ? i18n.t("thread:projectActions.toast.settleSkipped", { name })
      : i18n.t("thread:projectActions.toast.setupSkipped", { name });
  }
  if (run.skipped === "timed_out") return i18n.t("thread:projectActions.toast.timedOut", { name });
  if (run.skipped === "spawn_failed")
    return i18n.t("thread:projectActions.toast.notStarted", { name });
  return i18n.t("thread:projectActions.toast.failed", {
    name,
    status: run.exit?.status ?? -1,
  });
}

/**
 * A run failed: it could not start, ran too long, or exited non-zero. One
 * rein stopped on purpose (its thread settled, its terminal closed) did not,
 * whatever its exit.
 */
export function runFailed(run: ProjectActionRun): boolean {
  if (run.skipped === "stopped") return false;
  return run.skipped != null || (run.exit != null && run.exit.status !== 0);
}

/** How long skips of one file's commands keep adding to one toast. */
const SKIP_GROUP_MS = 60_000;

type SkipGroup = {
  runs: Set<string>;
  threads: Set<string>;
  toast: ToastId | null;
  at: number;
};

/**
 * Untrusted skips lately said, per computer, project and file content: the
 * auto-settle sweep can settle many threads of one unapproved project at
 * once, and that is one thing to say, not one per thread and action.
 */
const skipGroups = new Map<string, SkipGroup>();

function noticeSkip(run: ProjectActionRun): void {
  const key = [run.host, run.project_path ?? run.cwd, run.config_hash ?? ""].join("\u0000");
  const now = Date.now();
  let group = skipGroups.get(key);
  if (!group || now - group.at > SKIP_GROUP_MS) {
    group = { runs: new Set(), threads: new Set(), toast: null, at: now };
    skipGroups.set(key, group);
  }
  group.at = now;
  group.runs.add(run.run_id);
  if (run.thread_id) group.threads.add(run.thread_id);
  const many = group.runs.size > 1;
  const onlyThread = group.threads.size === 1 ? [...group.threads][0] : undefined;
  const threadTitle = onlyThread ? getState().threads[onlyThread]?.title : undefined;
  const description =
    group.threads.size > 1
      ? i18n.t("thread:projectActions.toast.inThreads", { count: group.threads.size })
      : threadTitle;
  // The words change as the group grows, so the old toast gives way.
  if (group.toast !== null) dismissToast(group.toast);
  group.toast = pushToast({
    variant: "error",
    title: many
      ? i18n.t("thread:projectActions.toast.skippedMany", { count: group.runs.size })
      : failureTitle(run),
    ...(description ? { description } : {}),
    action: {
      label: i18n.t("thread:projectActions.review"),
      onClick: () => openReview({ host: run.host, path: run.cwd }, run.thread_id ?? null),
    },
  });
}

/**
 * An automatic run that failed or was skipped gets one toast, with the way
 * to its output or to the review; skips of one unapproved file share one.
 * A manual run's terminal is already open.
 */
function noticeFrame(run: ProjectActionRun, client: ReinClient): void {
  const before = state.runs[run.run_id];
  putRun(run, client);
  if (run.trigger === "manual" || !runFailed(run)) return;
  if (before && runFailed(before)) return;
  if (run.skipped === "untrusted") {
    noticeSkip(run);
    return;
  }
  const thread = run.thread_id ? getState().threads[run.thread_id] : undefined;
  const description = thread?.title;
  pushToast({
    variant: "error",
    title: failureTitle(run),
    ...(description ? { description } : {}),
    ...(run.terminal_id
      ? {
          action: {
            label: i18n.t("thread:projectActions.showOutput"),
            onClick: () => showRunOutput(run),
          },
        }
      : {}),
  });
}

onProjectActionFrame((event, source) => {
  noticeFrame(event.run, source as ReinClient);
});

export function resetProjectConfigForTests(): void {
  state = { entries: {}, runs: {}, defaults: null, reviewing: null };
  written.clear();
  skipGroups.clear();
  for (const listener of [...listeners]) listener();
}
