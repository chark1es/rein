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
  ProjectConfigView,
  ProtoError,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { onProjectActionFrame } from "@/lib/client/frames";
import { getClient, useApp } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

export type ConfigEntry = {
  view: ProjectConfigView | null;
  loading: boolean;
  error: ProtoError | null;
  /** The client the entry was read from; another one makes it stale. */
  client: ReinClient;
};

export type Reviewing = {
  host: string;
  path: string;
  runAfter?: ProjectAction["name"];
  /** The computer the file is on, when it is not the one in front (Settings, ADR-159). */
  client?: ReinClient;
  /** That computer's name, which the review says the commands run on, with `client`. */
  computer?: string;
};

type State = {
  entries: Record<string, ConfigEntry>;
  runs: Record<string, ProjectActionRun & { client: ReinClient }>;
  defaults: { value: ProjectConfigDefaults; client: ReinClient } | null;
  reviewing: (Reviewing & { threadId: string | null }) | null;
};

let state: State = { entries: {}, runs: {}, defaults: null, reviewing: null };
const listeners = new Set<() => void>();

/** Writes the store; for this feature's lazily loaded parts. */
export function set(patch: Partial<State> | ((current: State) => Partial<State>)): void {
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

/** A number per client, so two computers' folders never share an entry. */
const clientIds = new WeakMap<ReinClient, number>();
let nextClientId = 1;

function clientId(client: ReinClient): number {
  let id = clientIds.get(client);
  if (id === undefined) {
    id = nextClientId++;
    clientIds.set(client, id);
  }
  return id;
}

/**
 * The entry for `path` on `host` as read through `client`: two computers can
 * have the same host id (the same WSL distro) and the same folder, so the
 * computer is part of the key (ADR-159).
 */
export function configKey(host: string, path: string, client: ReinClient = getClient()): string {
  return `${clientId(client)}\u0000${host}\u0000${path}`;
}

/** The host and folder an entry's key names. */
export function configKeyParts(key: string): { host: string; path: string } | null {
  const [, host, path] = key.split("\u0000");
  return host && path ? { host, path } : null;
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
  const key = configKey(host, path, entry.client);
  bump(key);
  set((current) => ({ entries: { ...current.entries, [key]: entry } }));
}

/** Keeps a view the daemon answered with; for this feature's lazily loaded parts. */
export function putView(view: ProjectConfigView, client: ReinClient, asked?: string): void {
  const entry = { view, loading: false, error: null, client };
  bump(configKey(view.host, view.path, client));
  if (asked) bump(configKey(view.host, asked, client));
  set((current) => {
    const entries = { ...current.entries, [configKey(view.host, view.path, client)]: entry };
    // The daemon answers with the canonical folder; keep the asked one too.
    if (asked && asked !== view.path) entries[configKey(view.host, asked, client)] = entry;
    return { entries };
  });
}

/** Reads in flight, per client and folder, so views asking together share one. */
const reading = new WeakMap<ReinClient, Map<string, Promise<void>>>();

/**
 * Reads `path`'s `rein.json` from the computer in front. What it showed
 * before stays while the read runs, so a menu does not flicker.
 */
export function loadProjectConfig(
  host: string,
  path: string,
  client: ReinClient = getClient(),
): Promise<void> {
  if (!client.projectConfig) return Promise.resolve();
  const key = configKey(host, path, client);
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
  /** Another computer's client (Settings, ADR-159); the one in front otherwise. */
  on: ReinClient | null = null,
): ConfigEntry | null {
  const frontOnline = useApp((app) => app.connection.status === "online");
  const client = on ?? getClient();
  // A computer Settings shows is online, or it would have no section.
  const online = on !== null || frontOnline;
  const supported = online && client.projectConfig;
  const entry = useProjectConfigState((current) =>
    host && path ? current.entries[configKey(host, path, client)] : undefined,
  );
  const current = entry && entry.client === client ? entry : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `client` and `refreshKey` are triggers
  useEffect(() => {
    if (supported && host && path) void loadProjectConfig(host, path, client);
  }, [supported, client, host, path, refreshKey]);
  return current;
}

/**
 * Whether the file names worktree commands this computer has not approved
 * (ADR-262). An approval of the file from an app that does not know them does
 * not cover them, so the review is offered again.
 */
export function worktreeCommandsPending(view: ProjectConfigView): boolean {
  const config = view.config;
  if (!config?.worktree_create && !config?.worktree_remove) return false;
  return !view.worktree_commands_approved;
}

/** Says a refused request in a toast, in the daemon's words. */
export function failure(error: unknown): void {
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

/** Withdraws this computer's approval of the project's file. */
export async function revokeProjectConfig(
  view: ProjectConfigView,
  client: ReinClient = getClient(),
): Promise<void> {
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

/** Counts run writes, so a listing knows which runs changed after it was asked. */
let runWrite = 0;
/** The write that last touched each run. */
const runWritten = new Map<string, number>();

/** Keeps a run's latest state; for this feature's lazily loaded parts. */
export function putRun(run: ProjectActionRun, client: ReinClient): void {
  runWrite += 1;
  runWritten.set(run.run_id, runWrite);
  set((current) => ({ runs: { ...current.runs, [run.run_id]: { ...run, client } } }));
}

/** A mark to pass to {@link reconcileRuns} for a listing asked now. */
export function runsMark(): number {
  return runWrite;
}

/**
 * Makes `threadId`'s runs from `client` what the daemon listed, as of `mark`
 * (taken when the listing was asked). A run it no longer lists is forgotten:
 * the daemon restarted or let it go, so its terminal is gone and its status
 * can't be trusted. A run whose frame arrived after `mark` is newer than the
 * listing and stays as that frame said.
 */
export function reconcileRuns(
  client: ReinClient,
  threadId: string,
  listed: ProjectActionRun[],
  mark: number,
): void {
  const newer = (runId: string) => (runWritten.get(runId) ?? 0) > mark;
  set((current) => {
    const runs = { ...current.runs };
    for (const [runId, run] of Object.entries(runs)) {
      if (run.client !== client || run.thread_id !== threadId || newer(runId)) continue;
      delete runs[runId];
      runWritten.delete(runId);
    }
    for (const run of listed) {
      if (newer(run.run_id)) continue;
      runWrite += 1;
      runWritten.set(run.run_id, runWrite);
      runs[run.run_id] = { ...run, client };
    }
    return { runs };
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

/**
 * The failure notices and "Show output" load on demand, in the thread extras
 * chunk with the menu's rows, so startup holds only what records a run.
 */
const loadNotices = () =>
  import("@/features/threads/ThreadExtrasDialogs").then((module) => module.noticeProjectActionRun);
const loadRunPreview = () =>
  import("@/features/threads/ThreadExtrasDialogs").then((module) => module.openRunPreview);

/**
 * Every run's frame is recorded at once. An automatic run that just failed
 * or was skipped is then said once (a manual run's terminal is already open).
 */
onProjectActionFrame((event, source) => {
  const run = event.run;
  const before = state.runs[run.run_id];
  putRun(run, source as ReinClient);
  // A setup step that serves a page opens it where its thread is on screen
  // (ADR-262). A manual run opens it on the device that asked, not here.
  if (!before && run.trigger === "worktree_create" && run.open_preview && !run.exit) {
    void loadRunPreview()
      .then((open) => open(run, source as ReinClient))
      .catch(() => undefined);
  }
  if (run.trigger === "manual" || !runFailed(run)) return;
  if (before && runFailed(before)) return;
  void loadNotices()
    .then((notice) => notice(run))
    .catch(() => undefined);
});

export function resetProjectConfigForTests(): void {
  state = { entries: {}, runs: {}, defaults: null, reviewing: null };
  written.clear();
  runWritten.clear();
  for (const listener of [...listeners]) listener();
}
