/**
 * The Workflows page's data: definitions, runs and the open run. It loads
 * with the page and follows `workflow_changed` events only while the page is
 * mounted; the startup store (`store.ts`) keeps the settings and questions.
 *
 * Everything here belongs to one computer's connection. Switching computers
 * clears it, and a reply that arrives after the switch is dropped, so the
 * page never shows another computer's runs. Every handshake (a reconnect
 * too) re-reads the lists and the open runs, since events sent while the
 * connection was down are not replayed.
 */
import { useEffect, useSyncExternalStore } from "react";
import type {
  ProtoError,
  WorkflowDefinition,
  WorkflowRequest,
  WorkflowRunDetail,
  WorkflowRunSummary,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import {
  expectBody,
  loadAsks,
  onWorkflowChanged,
  onWorkflowConnection,
  sendWorkflow,
  workflowGeneration,
} from "./store";

/** Which runs the list shows: every tag, and the exact subject. */
export type RunFilter = { tags: string[]; subject: string | null };

const NO_FILTER: RunFilter = { tags: [], subject: null };

export type WorkflowsPageState = {
  definitions: WorkflowDefinition[] | null;
  definitionsError: ProtoError | null;
  runs: WorkflowRunSummary[] | null;
  runsError: ProtoError | null;
  runFilter: RunFilter;
  /** Runs read one by one, by id. */
  details: Record<string, WorkflowRunDetail>;
  detailErrors: Record<string, ProtoError>;
  /** In-flight actions, by `kind:id`. */
  pending: Record<string, boolean>;
};

const initialState: WorkflowsPageState = {
  definitions: null,
  definitionsError: null,
  runs: null,
  runsError: null,
  runFilter: NO_FILTER,
  details: {},
  detailErrors: {},
  pending: {},
};

let state = initialState;
const listeners = new Set<() => void>();

/** Runs a page has open, re-read after every handshake. */
const openRuns = new Map<string, number>();

/** Clears everything read from the previous computer. */
function switchComputer(): void {
  state = { ...initialState, pending: state.pending };
  for (const listener of listeners) listener();
}

/** Re-reads what the page shows. */
function reloadAll(): void {
  void loadDefinitions();
  void loadRuns();
  void loadAsks();
  for (const runId of openRuns.keys()) void loadRun(runId);
}

const STALE = Symbol("stale");

/**
 * Sends a request and gives its reply only if the computer is the same. The
 * generation is the startup store's, so both stores agree on what a switch is.
 */
async function current<T>(request: () => Promise<T>): Promise<T | typeof STALE> {
  const asked = workflowGeneration();
  const result = await request();
  return asked === workflowGeneration() ? result : STALE;
}

// Cleared whether or not the page is open, so opening it later never shows
// the previous computer's runs first.
onWorkflowConnection((change) => {
  if (change === "switched") switchComputer();
});

function set(patch: Partial<WorkflowsPageState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

export function useWorkflowsPage<T>(selector: (state: WorkflowsPageState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(initialState),
  );
}

export function resetWorkflowsPageForTests(): void {
  state = initialState;
  openRuns.clear();
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = null;
  for (const listener of listeners) listener();
}

function setPending(key: string, value: boolean): void {
  const pending = { ...state.pending };
  if (value) pending[key] = true;
  else delete pending[key];
  set({ pending });
}

export async function loadDefinitions(): Promise<void> {
  const asked = workflowGeneration();
  try {
    const reply = await current(() => sendWorkflow({ type: "list" }));
    if (reply === STALE) return;
    const body = expectBody(reply, "workflow_definitions");
    set({ definitions: body.definitions, definitionsError: null });
  } catch (error) {
    if (asked === workflowGeneration()) set({ definitionsError: toProtoError(error) });
  }
}

export async function loadRuns(): Promise<void> {
  const asked = workflowGeneration();
  const filter = state.runFilter;
  try {
    const request: WorkflowRequest = { type: "runs", workflow: null, limit: 50 };
    if (filter.tags.length > 0) request.tags = filter.tags;
    if (filter.subject) request.subject = filter.subject;
    const reply = await current(() => sendWorkflow(request));
    // The filter changed while it was read: the newer read shows its own.
    if (reply === STALE || filter !== state.runFilter) return;
    const body = expectBody(reply, "workflow_runs");
    // An older computer ignores the filter and sends every run.
    set({ runs: body.runs.filter((run) => matchesFilter(run, filter)), runsError: null });
  } catch (error) {
    if (asked === workflowGeneration() && filter === state.runFilter) {
      set({ runsError: toProtoError(error) });
    }
  }
}

function matchesFilter(run: WorkflowRunSummary, filter: RunFilter): boolean {
  return (
    filter.tags.every((tag) => run.tags?.includes(tag)) &&
    (!filter.subject || run.subject === filter.subject)
  );
}

/** Reads `#tag` words as tags and the rest as the subject. */
export function parseRunFilter(text: string): RunFilter {
  const words = text.split(/\s+/).filter(Boolean);
  const tags = words.filter((word) => /^#./.test(word)).map((word) => word.slice(1));
  const subject = words.filter((word) => !/^#./.test(word)).join(" ");
  return { tags: [...new Set(tags)], subject: subject || null };
}

/** The filter as `parseRunFilter` reads it. */
export function runFilterText(filter: RunFilter): string {
  return [...filter.tags.map((tag) => `#${tag}`), ...(filter.subject ? [filter.subject] : [])].join(
    " ",
  );
}

/** Shows only matching runs. */
export function setRunFilter(filter: RunFilter): void {
  set({ runFilter: filter });
  void loadRuns();
}

export async function loadRun(runId: string): Promise<void> {
  const asked = workflowGeneration();
  try {
    const reply = await current(() => sendWorkflow({ type: "run", run_id: runId }));
    if (reply === STALE) return;
    remember(expectBody(reply, "workflow_run").run);
  } catch (error) {
    if (asked !== workflowGeneration()) return;
    const proto = toProtoError(error);
    const details = { ...state.details };
    // A run this computer does not have is not shown from an older read.
    if (proto.code === "not_found") delete details[runId];
    set({ details, detailErrors: { ...state.detailErrors, [runId]: proto } });
  }
}

/**
 * Keeps a run open: reads it now and after every handshake until the
 * returned function is called.
 */
export function watchRun(runId: string): () => void {
  openRuns.set(runId, (openRuns.get(runId) ?? 0) + 1);
  void loadRun(runId);
  return () => {
    const left = (openRuns.get(runId) ?? 1) - 1;
    if (left > 0) openRuns.set(runId, left);
    else openRuns.delete(runId);
  };
}

function remember(run: WorkflowRunDetail): void {
  const detailErrors = { ...state.detailErrors };
  delete detailErrors[run.summary.run_id];
  set({ details: { ...state.details, [run.summary.run_id]: run }, detailErrors });
}

/**
 * Starts a run; resolves to its id, or throws the error to show. Resolves to
 * null when the computer changed while it started: the run is the old
 * computer's, so the page does not open it.
 */
export async function startRun(
  workflow: string,
  payload: Record<string, string>,
): Promise<string | null> {
  const asked = workflowGeneration();
  setPending(`start:${workflow}`, true);
  try {
    const reply = await sendWorkflow({ type: "start", workflow, payload });
    if (asked !== workflowGeneration()) return null;
    const body = expectBody(reply, "workflow_runs");
    void loadRuns();
    void loadDefinitions();
    const run = body.runs[0];
    if (!run) {
      // i18n-ignore-next-line: an internal check that can only fail on a bug
      throw new Error("the computer started no run");
    }
    return run.run_id;
  } catch (error) {
    if (asked !== workflowGeneration()) return null;
    throw toProtoError(error);
  } finally {
    setPending(`start:${workflow}`, false);
  }
}

async function runAction(kind: "cancel" | "retry", runId: string): Promise<ProtoError | null> {
  const asked = workflowGeneration();
  setPending(`${kind}:${runId}`, true);
  try {
    const reply = await current(() =>
      sendWorkflow(
        kind === "cancel" ? { type: "cancel", run_id: runId } : { type: "retry", run_id: runId },
      ),
    );
    if (reply === STALE) return null;
    remember(expectBody(reply, "workflow_run").run);
    void loadRuns();
    return null;
  } catch (error) {
    return asked === workflowGeneration() ? toProtoError(error) : null;
  } finally {
    setPending(`${kind}:${runId}`, false);
  }
}

/** Sends a run the signal it waits for. Returns the error to show. */
export async function sendSignal(
  runId: string,
  name: string,
  payload: Record<string, unknown>,
): Promise<ProtoError | null> {
  const asked = workflowGeneration();
  try {
    const reply = await current(() =>
      sendWorkflow({ type: "signal", run_id: runId, name, payload }),
    );
    if (reply === STALE) return null;
    remember(expectBody(reply, "workflow_run").run);
    void loadRuns();
    return null;
  } catch (error) {
    return asked === workflowGeneration() ? toProtoError(error) : null;
  }
}

export const cancelRun = (runId: string) => runAction("cancel", runId);
export const retryRun = (runId: string) => runAction("retry", runId);

/**
 * Reveals a workflow's webhook path (admin only); null when the computer
 * changed while it was read.
 */
export async function webhookPath(workflow: string, rotate = false): Promise<string | null> {
  const reply = await current(() =>
    sendWorkflow(rotate ? { type: "rotate_webhook", workflow } : { type: "webhook_url", workflow }),
  );
  if (reply === STALE) return null;
  return expectBody(reply, "workflow_webhook_url").path;
}

let refreshTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Loads the lists and keeps them, and every open run, current while the page
 * is mounted. Several changes in a row re-read once.
 */
export function useWorkflowsPageFeed(enabled: boolean): void {
  useEffect(() => {
    if (!enabled) return;
    reloadAll();
    const stopConnection = onWorkflowConnection((change) => {
      if (change === "ready") reloadAll();
    });
    const changedRuns = new Set<string>();
    const stop = onWorkflowChanged((event) => {
      if (event.run_id) changedRuns.add(event.run_id);
      if (refreshTimer) clearTimeout(refreshTimer);
      refreshTimer = setTimeout(() => {
        refreshTimer = null;
        void loadRuns();
        void loadDefinitions();
        for (const runId of changedRuns) {
          if (state.details[runId] || openRuns.has(runId)) void loadRun(runId);
        }
        changedRuns.clear();
      }, 120);
    });
    return () => {
      stop();
      stopConnection();
      if (refreshTimer) clearTimeout(refreshTimer);
    };
  }, [enabled]);
}
