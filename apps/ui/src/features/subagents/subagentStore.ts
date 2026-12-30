/**
 * Live subagent state.
 *
 * The thread projection only keeps a summary item, so the delegation panel
 * reads `ListSubagents` once and then patches the views from
 * `SubagentSpawned` / `SubagentUpdated` / `SubagentFinished`. Every action goes
 * through the daemon; nothing here invents progress.
 */

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";

import type { Event, HarnessKind, HostId, SubagentId, SubagentView, ThreadId } from "@/gen";
import { harnessLabel } from "@/lib/entities";
import { i18n } from "@/lib/i18n";
import {
  getClient,
  onAppEvent,
  onClientChange,
  onConnectionReady,
  useApp,
} from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";
import {
  groupSubagents,
  nativeSubagentsOf,
  nestedRows,
  rowFromNative,
  rowFromView,
  type SubagentGroups,
  type SubagentRow,
  subagentTitle,
  unreachableLabel,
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

/** @internal Shared with the actions module. */
export function patch(next: Partial<SubagentStoreState>): void {
  subagentStore.setState({ ...subagentStore.getState(), ...next });
}

/** @internal */
export function entryFor(state: SubagentStoreState, threadId: ThreadId): SubagentEntry {
  return state.byThread[threadId] ?? emptyEntry();
}

/** `views` with one row changed. */
function withView(views: SubagentEntry["views"], view: SubagentView): SubagentEntry["views"] {
  // An update that carries only the child's own change keeps the nested
  // rows it had (ADR-157); one that carries them replaces them.
  const nested = view.nested ?? views[view.subagent_id]?.nested;
  return { ...views, [view.subagent_id]: nested ? { ...view, nested } : view };
}

/**
 * Changes one row. It says nothing about the thread's other rows, so the list
 * stays as read, unread or failed as it was.
 *
 * @internal
 */
export function upsert(
  threadId: ThreadId,
  view: SubagentView,
  options: { selected?: boolean } = {},
): void {
  const state = subagentStore.getState();
  const entry = entryFor(state, threadId);
  patch({
    byThread: {
      ...state.byThread,
      [threadId]: { ...entry, views: withView(entry.views, view) },
    },
    ...(options.selected ? { selected: view.subagent_id } : {}),
  });
}

/** @internal */
export function remove(threadId: ThreadId, id: SubagentId): void {
  const state = subagentStore.getState();
  const entry = entryFor(state, threadId);
  const views = { ...entry.views };
  delete views[id];
  patch({
    byThread: { ...state.byThread, [threadId]: { ...entry, views } },
    ...(state.selected === id ? { selected: null } : {}),
  });
}

/** List reads on their way, each with the live updates that came meanwhile. */
const reads = new Set<{ threadId: ThreadId; updates: SubagentView[] }>();

/**
 * Updates may have been missed or applied out of order: every list is read
 * again, at once by a view that shows it and otherwise when one opens.
 */
function markListsStale(): void {
  const byThread = Object.fromEntries(
    Object.entries(subagentStore.getState().byThread).map(([threadId, entry]) => [
      threadId,
      { ...entry, loaded: false },
    ]),
  );
  patch({ byThread });
}

/**
 * Another computer came to the front: its threads can have the ids of the last one's,
 * as a restored copy has, and a row here can be stopped or answered.
 */
function forgetLists(): void {
  reads.clear();
  patch({
    byThread: {},
    selected: null,
    cancelling: null,
    error: null,
    focus: null,
    focusTranscript: false,
  });
}

let started = false;

/** Starts the raw-event feed. Safe to call twice. */
export function initializeSubagents(): void {
  if (started) return;
  started = true;
  onConnectionReady(markListsStale);
  // Only the computer in front is heard, so one coming back is read anew as well.
  onClientChange(forgetLists);
  onAppEvent(({ event, replayed }: { event: Event; replayed?: boolean }) => {
    if (
      event.type !== "subagent_spawned" &&
      event.type !== "subagent_updated" &&
      event.type !== "subagent_finished"
    ) {
      return;
    }
    // Replayed history is never newer than a list's answer.
    if (!replayed) {
      for (const read of reads) {
        if (read.threadId === event.parent_thread_id) read.updates.push(event.subagent);
      }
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
  const read = { threadId, updates: [] as SubagentView[] };
  reads.add(read);
  // Another computer in front has threads of its own.
  const owner = frontOwner();
  try {
    const response = await getClient().request({
      type: "subagent",
      request: {
        type: "list_subagents",
        parent_thread: threadId,
        include_finished: true,
      },
    });
    if (response.type !== "subagents" || owner !== frontOwner()) return;
    const current = subagentStore.getState();
    const listed = Object.fromEntries(
      response.subagents.map((view) => [view.subagent_id, view]),
    ) as Record<SubagentId, SubagentView>;
    // An update that overtook the answer may be newer than it. If it is older,
    // the daemon sends the change the answer already has as an update too.
    const views = read.updates.reduce(withView, listed);
    patch({
      byThread: {
        ...current.byThread,
        [threadId]: { views, loading: false, loaded: true, error: null },
      },
    });
  } catch (error) {
    if (owner !== frontOwner()) return;
    const current = subagentStore.getState();
    const message = error instanceof Error ? error.message : String(error);
    patch({
      byThread: {
        ...current.byThread,
        [threadId]: { ...entryFor(current, threadId), loading: false, error: message },
      },
    });
  } finally {
    reads.delete(read);
  }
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
  const reinTask = useSubagentStore((state) => {
    const view = approval?.subagentId
      ? findView(state.byThread[threadId]?.views, approval.subagentId)
      : undefined;
    return view && subagentTitle(view);
  });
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
    const child = remote.subagents?.find(
      (nested) => nested.subagent_id === approval.nativeSubagent,
    );
    return (
      remote.native_subagents?.find((nested) => nested.task_id === approval.nativeSubagent)
        ?.title ??
      (child && subagentTitle(child))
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
    i18n.t("threadShell:approval.theHost");
  return {
    harness: harnessKind ? harnessLabel(harnessKind) : i18n.t("threadShell:approval.agent"),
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
      ? i18n.t("threadShell:approval.fromSubagentOn", { name: asker, computer })
      : i18n.t("threadShell:approval.fromSubagentUnnamedOn", { computer });
  }
  return asker
    ? i18n.t("threadShell:approval.fromSubagent", { name: asker })
    : i18n.t("threadShell:approval.fromSubagentUnnamed");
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

// The actions and the transcript reader load with the screens that use them
// (the Subagents tab, the phone sheet, the Delegate dialog), not at startup.
