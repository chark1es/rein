/**
 * Live subagent state.
 *
 * The thread projection only keeps a summary item, so the delegation panel
 * reads `ListSubagents` once and then patches the views from
 * `SubagentSpawned` / `SubagentUpdated` / `SubagentFinished`. Every action goes
 * through the daemon; nothing here invents progress.
 */

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";

import type {
  Event,
  HarnessKind,
  HostId,
  NativeSubagent,
  NativeSubagentTranscript,
  SpawnSubagentRequest,
  SubagentId,
  SubagentIsolation,
  SubagentView,
  ThreadId,
} from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import { getClient, onAppEvent, pushToast, threadTarget, useApp } from "@/lib/store/appStore";

import { unreachableLabel } from "./remoteSubagents";
import {
  groupSubagents,
  nativeSubagentsOf,
  nestedId,
  nestedRows,
  rowFromNative,
  rowFromView,
  type SubagentGroups,
  type SubagentRow,
} from "./subagentRows";

export type SubagentEntry = {
  views: Record<SubagentId, SubagentView>;
  loading: boolean;
  loaded: boolean;
  error: string | null;
};

export type SubagentStoreState = {
  byThread: Record<ThreadId, SubagentEntry>;
  selected: SubagentId | null;
  spawning: boolean;
  cancelling: SubagentId | null;
  delegateOpen: boolean;
  error: string | null;
  /** A row the timeline asked the panel to show (`sa:…` or `native:…`). */
  focus: string | null;
  /** Whether the focused row opens on its transcript (ADR-156). */
  focusTranscript: boolean;
};

function emptyEntry(): SubagentEntry {
  return { views: {}, loading: false, loaded: false, error: null };
}

type Store = {
  getState: () => SubagentStoreState;
  setState: (next: SubagentStoreState) => void;
  subscribe: (listener: () => void) => () => void;
};

function createStore(initial: SubagentStoreState): Store {
  let state = initial;
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    setState: (next) => {
      state = next;
      for (const listener of listeners) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const subagentStore = createStore({
  byThread: {},
  selected: null,
  spawning: false,
  cancelling: null,
  delegateOpen: false,
  error: null,
  focus: null,
  focusTranscript: false,
});

export function useSubagentStore<T>(selector: (state: SubagentStoreState) => T): T {
  return useSyncExternalStore(
    subagentStore.subscribe,
    () => selector(subagentStore.getState()),
    () => selector(subagentStore.getState()),
  );
}

function patch(next: Partial<SubagentStoreState>): void {
  subagentStore.setState({ ...subagentStore.getState(), ...next });
}

function entryFor(state: SubagentStoreState, threadId: ThreadId): SubagentEntry {
  return state.byThread[threadId] ?? emptyEntry();
}

function upsert(
  threadId: ThreadId,
  view: SubagentView,
  options: { selected?: boolean } = {},
): void {
  const state = subagentStore.getState();
  const entry = entryFor(state, threadId);
  // An update that carries only the child's own change keeps the nested
  // rows it had (ADR-157); one that carries them replaces them.
  const previous = entry.views[view.subagent_id];
  const next =
    view.nested === undefined && previous?.nested ? { ...view, nested: previous.nested } : view;
  const views = { ...entry.views, [view.subagent_id]: next };
  patch({
    byThread: {
      ...state.byThread,
      [threadId]: { ...entry, views, loaded: true, error: null },
    },
    ...(options.selected ? { selected: view.subagent_id } : {}),
  });
}

function remove(threadId: ThreadId, id: SubagentId): void {
  const state = subagentStore.getState();
  const entry = entryFor(state, threadId);
  const views = { ...entry.views };
  delete views[id];
  patch({
    byThread: { ...state.byThread, [threadId]: { ...entry, views } },
    ...(state.selected === id ? { selected: null } : {}),
  });
}

let started = false;

/** Starts the raw-event feed. Safe to call twice. */
export function initializeSubagents(): void {
  if (started) return;
  started = true;
  onAppEvent(({ event }: { event: Event }) => {
    if (
      event.type !== "subagent_spawned" &&
      event.type !== "subagent_updated" &&
      event.type !== "subagent_finished"
    ) {
      return;
    }
    upsert(event.parent_thread_id, event.subagent);
  });
}

export function getSubagentEntry(threadId: ThreadId): SubagentEntry {
  return entryFor(subagentStore.getState(), threadId);
}

export function subagentCount(threadId: ThreadId): number {
  return Object.keys(getSubagentEntry(threadId).views).length;
}

export function waitingSubagentCount(threadId: ThreadId): number {
  return Object.values(getSubagentEntry(threadId).views).filter(
    (view) => view.state === "awaiting_approval",
  ).length;
}

export function useSubagentViews(threadId: ThreadId): SubagentView[] {
  const views = useSubagentStore((state) => state.byThread[threadId]?.views);
  return Object.values(views ?? {}).sort(
    (a, b) =>
      a.depth - b.depth ||
      Date.parse(a.created_at) - Date.parse(b.created_at) ||
      a.subagent_id.localeCompare(b.subagent_id),
  );
}

/**
 * Every subagent of a thread as one list of rows: rein's own and the
 * harness's own (ADR-155), grouped live-first with finished ones apart.
 */
export function useSubagentRows(threadId: ThreadId): SubagentGroups & { rows: SubagentRow[] } {
  const views = useSubagentViews(threadId);
  const log = useApp((state) => state.logs[threadId]);
  const thread = useApp((state) => state.threads[threadId]);
  return useMemo(() => {
    const rows = [
      ...views.flatMap((view) => [rowFromView(view), ...nestedRows(view)]),
      ...nativeSubagentsOf(log).map((subagent) => rowFromNative(subagent, thread)),
    ];
    return { ...groupSubagents(rows), rows };
  }, [views, log, thread]);
}

/** The current time, ticking every second while `live` is true. */
export function useNow(live: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [live]);
  return now;
}

/** Header badge shared by the desktop panel and the phone sheet. */
export function useSubagentCount(threadId: ThreadId): {
  total: number;
  waiting: number;
  loading: boolean;
} {
  const { total, waiting } = useSubagentRows(threadId);
  const loading = useSubagentStore((state) => state.byThread[threadId]?.loading ?? false);
  return { total, waiting, loading };
}

export function useSubagentLoading(threadId: ThreadId): boolean {
  return useSubagentStore((state) => state.byThread[threadId]?.loading ?? false);
}

export function useSubagentError(threadId: ThreadId): string | null {
  return useSubagentStore((state) => state.byThread[threadId]?.error ?? null);
}

export function selectSubagent(id: SubagentId | null): void {
  patch({ selected: id });
}

/**
 * Opens the Subagents tab on one row (`sa:<id>` or `native:<task id>`), the
 * way a subagent line in the timeline does.
 */
export function focusSubagent(key: string, transcript = false): void {
  patch({ focus: key, focusTranscript: transcript });
  window.dispatchEvent(new CustomEvent("rein:subagents"));
}

/** The panel took the focused row. */
export function clearSubagentFocus(): void {
  patch({ focus: null, focusTranscript: false });
}

/** How often an open transcript is read again while its subagent works. */
const TRANSCRIPT_POLL_MS = 1_500;

export type TranscriptState = {
  transcript: NativeSubagentTranscript | null;
  loading: boolean;
  error: string | null;
};

/**
 * Folds a partial answer (only the entries changed after the cursor) into
 * what was read before, by item id; a full answer replaces it.
 */
export function mergeTranscript(
  previous: NativeSubagentTranscript | null,
  next: NativeSubagentTranscript,
): NativeSubagentTranscript {
  if (!next.partial || !previous) return next;
  if (next.entries.length === 0) return { ...previous, cursor: next.cursor };
  const entries = [...previous.entries];
  const index = new Map(entries.map((entry, position) => [entry.item.item_id, position]));
  for (const entry of next.entries) {
    const at = index.get(entry.item.item_id);
    if (at === undefined) {
      index.set(entry.item.item_id, entries.length);
      entries.push(entry);
    } else {
      entries[at] = entry;
    }
  }
  return { ...next, entries, partial: false, truncated: previous.truncated || next.truncated };
}

/**
 * Reads what one of the harness's own subagents did, from the harness's own
 * record of it on the thread's computer (ADR-156). Read again every
 * {@link TRANSCRIPT_POLL_MS} while the subagent is live, and once more when
 * it finishes, so the view follows it as T3 Code's child thread does. Each
 * read after the first asks only for what changed since the last one.
 */
export function useNativeTranscript(
  threadId: ThreadId,
  subagent: NativeSubagent,
  live: boolean,
): TranscriptState & { reload: () => void } {
  const [state, setState] = useState<TranscriptState>({
    transcript: null,
    loading: true,
    error: null,
  });
  const [round, setRound] = useState(0);
  const { task_id: taskId } = subagent;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `round` is the reload trigger, and a live change reads once more as it finishes.
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    let current: NativeSubagentTranscript | null = null;
    const read = async () => {
      const { threadId: own, client } = threadTarget(threadId);
      if (!client) {
        setState((previous) => ({ ...previous, loading: false, error: null }));
        return;
      }
      try {
        const response = await client.request({
          type: "subagent",
          request: {
            type: "get_native_subagent_transcript",
            thread_id: own,
            task_id: taskId,
            ...(current?.found ? { after: current.cursor } : {}),
          },
        });
        if (cancelled) return;
        if (response.type === "native_subagent_transcript") {
          current = mergeTranscript(current, response.transcript);
          setState({ transcript: current, loading: false, error: null });
        }
      } catch (error) {
        if (cancelled) return;
        setState((previous) => ({
          ...previous,
          loading: false,
          error: error instanceof Error ? error.message : String(error),
        }));
      }
      if (live && !cancelled) timer = window.setTimeout(read, TRANSCRIPT_POLL_MS);
    };
    void read();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [threadId, taskId, live, round]);
  return { ...state, reload: () => setRound((value) => value + 1) };
}

export function openDelegate(): void {
  patch({ delegateOpen: true });
}

export function closeDelegate(): void {
  patch({ delegateOpen: false });
}

export function useSelectedSubagent(): SubagentView | null {
  return useSubagentStore((state) => {
    if (!state.selected) return null;
    for (const entry of Object.values(state.byThread)) {
      const view = entry.views[state.selected];
      if (view) return view;
    }
    return null;
  });
}

/** Loads the children of one parent thread. */
export async function loadSubagents(threadId: ThreadId, force = false): Promise<void> {
  const state = subagentStore.getState();
  const entry = entryFor(state, threadId);
  if (!force && (entry.loading || entry.loaded)) return;
  patch({
    byThread: {
      ...state.byThread,
      [threadId]: { ...entry, loading: true, error: null },
    },
  });
  try {
    const response = await getClient().request({
      type: "subagent",
      request: {
        type: "list_subagents",
        parent_thread: threadId,
        include_finished: true,
      },
    });
    if (response.type !== "subagents") return;
    const current = subagentStore.getState();
    const views = Object.fromEntries(
      response.subagents.map((view) => [view.subagent_id, view]),
    ) as Record<SubagentId, SubagentView>;
    patch({
      byThread: {
        ...current.byThread,
        [threadId]: { views, loading: false, loaded: true, error: null },
      },
    });
  } catch (error) {
    const current = subagentStore.getState();
    const message = error instanceof Error ? error.message : String(error);
    patch({
      byThread: {
        ...current.byThread,
        [threadId]: { ...entryFor(current, threadId), loading: false, error: message },
      },
    });
  }
}

export type SpawnInput = {
  parentThread: ThreadId;
  task: string;
  harness: HarnessKind | null;
  host: HostId | null;
  /** On another computer, the project there to run in (ADR-157). */
  workspace?: string | null;
  model: string | null;
  isolation: SubagentIsolation;
  maxTurns: number | null;
  maxWallTimeSecs: number | null;
  maxTokens: number | null;
  contextSummary: string | null;
};

/** Spawns a child and folds the returned view into the panel. */
export async function spawnSubagent(input: SpawnInput): Promise<boolean> {
  const task = input.task.trim();
  if (!task) return false;
  patch({ spawning: true, error: null });
  const request: SpawnSubagentRequest = {
    parent_thread: input.parentThread,
    task,
    harness: input.harness,
    host: input.host,
    ...(input.workspace?.trim() ? { workspace: input.workspace.trim() } : {}),
    model: input.model?.trim() ? input.model.trim() : null,
    isolation: input.isolation,
    context: input.contextSummary?.trim()
      ? { kind: "summary", summary: input.contextSummary.trim() }
      : { kind: "none" },
    budget: {
      max_turns: input.maxTurns,
      max_wall_time_secs: input.maxWallTimeSecs,
      max_tokens: input.maxTokens,
    },
  };
  try {
    const response = await getClient().request({
      type: "subagent",
      request: { type: "spawn_subagent", request },
    });
    if (response.type !== "subagent") return false;
    upsert(input.parentThread, response.subagent, { selected: true });
    pushToast({
      variant: "success",
      title: i18n.t("thread:subagents.toasts.delegated", {
        harness: harnessLabel(response.subagent.harness),
      }),
    });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.delegateFailed"),
      description: message,
    });
    return false;
  } finally {
    patch({ spawning: false });
  }
}

/** Cancels a child and updates its row from the daemon's answer. */
export async function cancelSubagent(view: SubagentView): Promise<void> {
  patch({ cancelling: view.subagent_id, error: null });
  try {
    const response = await getClient().request({
      type: "subagent",
      request: { type: "cancel_subagent", subagent_id: view.subagent_id },
    });
    if (response.type === "subagent") {
      upsert(response.subagent.parent_thread_id, response.subagent);
    }
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.cancelled") });
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.cancelFailed"),
      description: message,
    });
  } finally {
    patch({ cancelling: null });
  }
}

/**
 * Stops a subagent nested in a child on another computer (ADR-157): the
 * child's own harness subagent or a rein subagent it started. The request
 * goes through the parent's daemon to that computer, which decides; the
 * row updates from the child's next report.
 */
export async function stopNestedSubagent(row: SubagentRow): Promise<boolean> {
  const via = row.via;
  if (!via) return false;
  patch({ cancelling: row.key as SubagentId, error: null });
  try {
    await getClient().request({
      type: "subagent",
      request: {
        type: "stop_nested_subagent",
        subagent_id: via.subagent_id,
        nested_id: nestedId(row),
      },
    });
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.stopped") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.stopFailed"),
      description: message,
    });
    return false;
  } finally {
    patch({ cancelling: null });
  }
}

/**
 * Hands a finished rein subagent a follow-up message (T3 Code's follow-up):
 * its thread continues with a new turn, on its own computer, and the record
 * follows it again.
 */
export async function followUpSubagent(view: SubagentView, message: string): Promise<boolean> {
  const text = message.trim();
  if (!text) return false;
  try {
    const response = await getClient().request({
      type: "subagent",
      request: { type: "follow_up_subagent", subagent_id: view.subagent_id, message: text },
    });
    if (response.type === "subagent") {
      upsert(response.subagent.parent_thread_id, response.subagent);
    }
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.followUpSent") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.followUpFailed"),
      description: message,
    });
    return false;
  }
}

/**
 * Stops one of the harness's own subagents (ADR-155). The harness reports it
 * stopped through the thread's stream, which updates the row.
 */
export async function stopNativeSubagent(threadId: ThreadId, taskId: string): Promise<boolean> {
  patch({ cancelling: `native:${taskId}` as SubagentId, error: null });
  try {
    const { threadId: own, client } = threadTarget(threadId);
    await (client ?? getClient()).request({
      type: "subagent",
      request: { type: "stop_native_subagent", thread_id: own, task_id: taskId },
    });
    pushToast({ variant: "success", title: i18n.t("thread:subagents.toasts.stopped") });
    return true;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    patch({ error: message });
    pushToast({
      variant: "error",
      title: i18n.t("thread:subagents.toasts.stopFailed"),
      description: message,
    });
    return false;
  } finally {
    patch({ cancelling: null });
  }
}

/** Forgets a finished row locally; the daemon keeps its record. */
export function dismissSubagent(threadId: ThreadId, id: SubagentId): void {
  remove(threadId, id);
}

/**
 * Which subagent raised an approval, for the card that asks the person
 * (ADR-155): `undefined` when the thread's own agent asks, `null` when a
 * subagent asks whose name is not known here, else its title.
 */
export function useApprovalAsker(
  threadId: ThreadId,
  approval: { subagentId?: SubagentId | null; nativeSubagent?: string | null } | undefined,
): string | null | undefined {
  const reinTask = useSubagentStore((state) =>
    approval?.subagentId
      ? findView(state.byThread[threadId]?.views, approval.subagentId)?.task
      : undefined,
  );
  const nativeTitle = useApp((state) => {
    const taskId = approval?.nativeSubagent;
    if (!taskId) return undefined;
    for (const turn of state.logs[threadId]?.turns ?? []) {
      for (const item of turn.items) {
        if (item.kind === "native_subagent" && item.subagent.task_id === taskId) {
          return item.subagent.title;
        }
      }
    }
    return undefined;
  });
  // A subagent nested in a child on another computer asked (ADR-157): the
  // child's record names it among the subagents that computer reported.
  const nestedTitle = useSubagentStore((state) => {
    if (!approval?.subagentId || !approval.nativeSubagent) return undefined;
    const view = findView(state.byThread[threadId]?.views, approval.subagentId);
    const remote = view?.remote ?? view?.nested;
    if (!remote) return undefined;
    return (
      remote.native_subagents?.find((nested) => nested.task_id === approval.nativeSubagent)
        ?.title ??
      remote.subagents?.find((nested) => nested.subagent_id === approval.nativeSubagent)?.task
    );
  });
  if (!approval?.subagentId && !approval?.nativeSubagent) return undefined;
  return nestedTitle ?? reinTask ?? nativeTitle ?? null;
}

/** One subagent of `views` by id: a child, or one nested in a child. */
function findView(
  views: Record<SubagentId, SubagentView> | undefined,
  id: SubagentId,
): SubagentView | undefined {
  if (!views) return undefined;
  const own = views[id];
  if (own) return own;
  for (const view of Object.values(views)) {
    const nested = (view.remote ?? view.nested)?.subagents?.find(
      (child) => child.subagent_id === id,
    );
    if (nested) return nested;
  }
  return undefined;
}

/**
 * Where the asker of an approval runs, for the card's heading and folder
 * (ADR-157): its harness, its computer and its folder, not the parent's.
 * `undefined` when the thread's own agent asks. A field is `null` while it
 * is not known here yet, and the card leaves it out rather than show the
 * parent's. `sameSession` is set for one of the thread's own harness
 * subagents, which runs in the thread's session, computer and folder.
 */
export type AskerPlace = {
  harness: HarnessKind | null;
  host: HostId | null;
  computer: string | null;
  workspace: string | null;
  sameSession: boolean;
};

export function useApprovalAskerPlace(
  threadId: ThreadId,
  approval: { subagentId?: SubagentId | null; nativeSubagent?: string | null } | undefined,
): AskerPlace | undefined {
  const view = useSubagentStore((state) =>
    approval?.subagentId
      ? findView(state.byThread[threadId]?.views, approval.subagentId)
      : undefined,
  );
  const ownNative = useApp((state) => {
    const taskId = approval?.nativeSubagent;
    if (!taskId || approval?.subagentId) return undefined;
    for (const turn of state.logs[threadId]?.turns ?? []) {
      for (const item of turn.items) {
        if (item.kind === "native_subagent" && item.subagent.task_id === taskId) {
          return item.subagent;
        }
      }
    }
    return undefined;
  });
  if (!approval?.subagentId && !approval?.nativeSubagent) return undefined;
  if (!approval.subagentId) {
    return {
      harness: ownNative?.harness ?? null,
      host: null,
      computer: null,
      workspace: null,
      sameSession: true,
    };
  }
  if (!view) {
    return { harness: null, host: null, computer: null, workspace: null, sameSession: false };
  }
  const place: AskerPlace = {
    harness: view.harness,
    host: view.host,
    computer: view.remote?.machine_name ?? null,
    workspace: view.workspace_path || null,
    sameSession: false,
  };
  // A subagent nested in the child asked: its own harness and folder.
  const lists = view.remote ?? view.nested;
  const nestedId = approval.nativeSubagent;
  if (lists && nestedId) {
    const native = lists.native_subagents?.find((nested) => nested.task_id === nestedId);
    if (native) return { ...place, harness: native.harness ?? view.harness };
    const child = lists.subagents?.find((nested) => nested.subagent_id === nestedId);
    if (child) {
      return { ...place, harness: child.harness, workspace: child.workspace_path || null };
    }
  }
  return place;
}

/**
 * The heading words and folder of an approval card: the asker's harness,
 * computer and folder, the thread's own when its own agent asks, and
 * generic words for what is not known yet.
 */
export function useApprovalPlaceText(
  thread: { harness: HarnessKind; host: HostId; workspace_path: string } | undefined,
  approval: { subagentId?: SubagentId | null; nativeSubagent?: string | null } | undefined,
  threadId: ThreadId,
): { harness: string; host: string; workspace: string | null } {
  const place = useApprovalAskerPlace(threadId, approval);
  const hosts = useApp((state) => state.hosts);
  const own = place === undefined || place.sameSession;
  const harnessKind = place?.harness ?? (own ? thread?.harness : null);
  const hostId = own ? thread?.host : place?.host;
  const host =
    (own ? null : place?.computer) ??
    (hostId ? (hosts[hostId]?.name ?? hostId) : null) ??
    i18n.t("thread:approval.theHost");
  return {
    harness: harnessKind ? harnessLabel(harnessKind) : i18n.t("thread:approval.agent"),
    host,
    workspace: own ? (thread?.workspace_path ?? null) : (place?.workspace ?? null),
  };
}

/**
 * The line that names who asked an approval on the parent's card: the
 * subagent, and the computer it runs on when that is another one (ADR-157).
 * `undefined` when the thread's own agent asks.
 */
export function useApprovalAskerLine(
  threadId: ThreadId,
  approval: { subagentId?: SubagentId | null; nativeSubagent?: string | null } | undefined,
): string | undefined {
  const asker = useApprovalAsker(threadId, approval);
  const computer = useSubagentStore((state) =>
    approval?.subagentId
      ? state.byThread[threadId]?.views[approval.subagentId]?.remote?.machine_name
      : undefined,
  );
  if (asker === undefined) return undefined;
  if (computer) {
    return asker
      ? i18n.t("thread:approval.fromSubagentOn", { name: asker, computer })
      : i18n.t("thread:approval.fromSubagentUnnamedOn", { computer });
  }
  return asker
    ? i18n.t("thread:approval.fromSubagent", { name: asker })
    : i18n.t("thread:approval.fromSubagentUnnamed");
}

/**
 * "Can't reach <computer>" while the subagent that asked runs on another
 * computer the parent's daemon cannot reach now (ADR-157): an answer would
 * not get there, so the card says so.
 */
export function useApprovalUnreachable(
  threadId: ThreadId,
  approval: { subagentId?: SubagentId | null } | undefined,
): string | null {
  const view = useSubagentStore((state) =>
    approval?.subagentId ? state.byThread[threadId]?.views[approval.subagentId] : undefined,
  );
  return view ? unreachableLabel(view) : null;
}

/** A mirrored approval's prompt without the daemon's `[Subagent]` tag. */
export function approvalPromptText(approval: {
  prompt: string;
  subagentId?: SubagentId | null;
}): string {
  return approval.subagentId ? approval.prompt.replace(/^\[Subagent\]\s*/, "") : approval.prompt;
}
