/** Record project runs immediately, including before any project menu or review has loaded. */
import { useSyncExternalStore } from "react";

import type {
  ProjectAction,
  ProjectActionRun,
  ProjectConfigDefaults,
  ProjectConfigView,
  ProtoError,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { onProjectActionFrame } from "@/lib/client/frames";
import { ensureNamespaces } from "@/lib/i18n";
import { clientMachineKey, getClient } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { pageOwner } from "@/lib/store/pageOwner";

export type ConfigEntry = {
  view: ProjectConfigView | null;
  loading: boolean;
  error: ProtoError | null;
  /** The client the entry was read from, and the computer it led to; another one makes it stale. */
  client: ReinClient;
  computer: number;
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

/**
 * The computer a run is on: how it is reached, and which one that was. Hosts, folders
 * and threads can be named alike on two.
 */
export type Place = { machine: MachineKey; owner: string };

/** Where `client` leads now, or null for a connection that is nobody's any more. */
export function placeOf(client: ReinClient): Place | null {
  const machine = clientMachineKey(client);
  return machine === null ? null : { machine, owner: pageOwner(machine) };
}

type State = {
  entries: Record<string, ConfigEntry>;
  runs: Record<string, ProjectActionRun & { client: ReinClient }>;
  defaults: { value: ProjectConfigDefaults; client: ReinClient } | null;
  /**
   * Everything asked from the review goes to `client`, whichever computer is in front by
   * then, and only while it leads to the computer it `reached` as the review opened.
   */
  reviewing: (Reviewing & { client: ReinClient; reached: number; threadId: string | null }) | null;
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

/** Opens the review of `path`'s file; `runAfter` runs that action once approved. */
export function openReview(review: Reviewing, threadId: string | null = null): void {
  const client = review.client ?? getClient();
  set({ reviewing: { ...review, client, reached: client.computer, threadId } });
}

export function closeReview(): void {
  set({ reviewing: null });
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
  Promise.all([
    import("@/features/threads/ThreadExtrasDialogs"),
    ensureNamespaces(["thread"]),
  ]).then(([module]) => module.noticeProjectActionRun);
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
  // (ADR-280). A manual run opens it on the device that asked, not here.
  if (!before && run.trigger === "worktree_create" && run.open_preview && !run.exit) {
    void loadRunPreview()
      .then((open) => open(run, source as ReinClient))
      .catch(() => undefined);
  }
  if (run.trigger === "manual" || !runFailed(run)) return;
  if (before && runFailed(before)) return;
  // Whose it is, before the wait: another computer can have its key after it.
  const on = placeOf(source as ReinClient);
  if (on === null) return;
  void loadNotices()
    .then((notice) => notice(run, on))
    .catch(() => undefined);
});

export function resetProjectRunsForTests(): void {
  state = { entries: {}, runs: {}, defaults: null, reviewing: null };
  runWritten.clear();
  for (const listener of [...listeners]) listener();
}
