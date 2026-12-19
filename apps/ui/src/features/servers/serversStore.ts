/**
 * The dev servers of a thread, as the computer that runs it pushes them
 * (ADR-158).
 *
 * Nothing polls: the client asks its computer to watch a thread, and the
 * daemon pushes `local_servers_changed` while that thread's list changes. A
 * connection may follow a few threads at once, and two kinds of user hold a
 * thread's watch:
 *
 * - a view (the Servers list, an open server page), on the computer in front;
 * - a forward (`openServer.ts`), on the client that opened it, so a page kept
 *   open in the system browser still hears its server stop or the tunnel turn
 *   off after every panel closed or another computer came to the front.
 *
 * A thread is unwatched shortly after its last user lets go, so the computer
 * stops scanning once nothing needs the list. A reconnect watches every held
 * thread again, and a stopped client forgets its watches.
 *
 * While the app's window is hidden, every watch is sent again as a
 * `background` one: the computer keeps those lists at a slow pace instead of
 * every couple of seconds. Showing the window watches them again in the
 * foreground, which also scans at once, so the list shown is current
 * (ADR-205).
 */

import { useEffect, useSyncExternalStore } from "react";
import type { LocalServersView, ProtoError, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { onLocalServersFrame } from "@/lib/client/frames";
import { getClient, onClientChange } from "@/lib/store/appStore";

export type ServersState = {
  status: "loading" | "ready" | "unsupported" | "error";
  view: LocalServersView | null;
  error: ProtoError | null;
};

const LOADING: ServersState = { status: "loading", view: null, error: null };

/** How long a thread stays watched after its last user lets go. */
const RELEASE_MS = 250;

type ThreadWatch = {
  /** Views that show this thread's list or one of its pages. */
  views: number;
  /** Forwards that need to hear about this thread's servers. */
  holders: Set<(view: LocalServersView) => void>;
  /** Counts watch requests, so a late answer never overwrites a newer one. */
  generation: number;
  releaseTimer: ReturnType<typeof setTimeout> | null;
};

type ClientWatches = {
  threads: Map<string, ThreadWatch>;
  off: () => void;
};

const watching = new Map<ReinClient, ClientWatches>();
/** Each client's answers, by thread. */
const states = new WeakMap<ReinClient, Map<string, ServersState>>();
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function set(client: ReinClient, threadId: string, state: ServersState): void {
  let byThread = states.get(client);
  if (!byThread) {
    byThread = new Map();
    states.set(client, byThread);
  }
  byThread.set(threadId, state);
  notify();
}

function stateOf(client: ReinClient, threadId: string): ServersState {
  return states.get(client)?.get(threadId) ?? LOADING;
}

/** Where `client`'s list for `threadId` stands (loading until a watch answers). */
export function serversStatus(client: ReinClient, threadId: string): ServersState {
  return stateOf(client, threadId);
}

/** The last list `client` reported for `threadId`, if it has one. */
export function latestServers(client: ReinClient, threadId: string): LocalServersView | null {
  const state = states.get(client)?.get(threadId);
  return state?.status === "ready" ? state.view : null;
}

function applyView(client: ReinClient, view: LocalServersView): void {
  const entry = watching.get(client)?.threads.get(view.thread_id);
  if (!entry) return;
  set(client, view.thread_id, { status: "ready", view, error: null });
  for (const holder of [...entry.holders]) holder(view);
}

/** Whether nobody can see the app (its window is hidden or minimized). */
function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

async function watch(client: ReinClient, threadId: string, entry: ThreadWatch): Promise<void> {
  const mine = ++entry.generation;
  if (stateOf(client, threadId).status !== "ready") set(client, threadId, LOADING);
  try {
    const answer = (await client.request({
      type: "local_servers",
      request: hidden()
        ? { type: "watch", thread_id: threadId, background: true }
        : { type: "watch", thread_id: threadId },
    })) as ResponseBody;
    if (watching.get(client)?.threads.get(threadId) !== entry || mine !== entry.generation) return;
    if (answer.type !== "local_servers") return;
    applyView(client, answer.view);
  } catch (error) {
    if (watching.get(client)?.threads.get(threadId) !== entry || mine !== entry.generation) return;
    const proto = toProtoError(error);
    const unsupported = clientSource(proto)?.kind === "localServersUnsupported";
    set(client, threadId, {
      status: unsupported ? "unsupported" : "error",
      view: null,
      error: unsupported ? null : proto,
    });
  }
}

/** Listens for pushes from the first watch on, not at import. */
let hooked = false;
function hook(): void {
  if (hooked) return;
  hooked = true;
  // Every frame names the client it arrived on (`lib/client/frames.ts`).
  onLocalServersFrame((view, source) => applyView(source as ReinClient, view));
  // Hidden or shown again: every held watch changes pace.
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", () => {
      for (const [client, entry] of watching) {
        for (const [threadId, thread] of entry.threads) void watch(client, threadId, thread);
      }
    });
  }
}

function forget(client: ReinClient): void {
  const entry = watching.get(client);
  if (!entry) return;
  watching.delete(client);
  states.delete(client);
  entry.off();
  for (const thread of entry.threads.values()) {
    if (thread.releaseTimer) clearTimeout(thread.releaseTimer);
  }
  notify();
}

function clientWatches(client: ReinClient): ClientWatches {
  let entry = watching.get(client);
  if (entry) return entry;
  // Every reconnect starts a connection that watches nothing.
  const offReady = client.onReady(() => {
    const current = watching.get(client);
    if (!current) return;
    for (const [threadId, thread] of current.threads) void watch(client, threadId, thread);
  });
  // A stopped client's computer was removed or replaced.
  const offStop = client.onStop(() => forget(client));
  entry = {
    threads: new Map(),
    off: () => {
      offReady();
      offStop();
    },
  };
  watching.set(client, entry);
  return entry;
}

/** Takes one use of `client`'s watch of `threadId`, starting it if needed. */
function take(client: ReinClient, threadId: string): ThreadWatch {
  hook();
  const { threads } = clientWatches(client);
  let entry = threads.get(threadId);
  if (entry) {
    if (entry.releaseTimer) {
      clearTimeout(entry.releaseTimer);
      entry.releaseTimer = null;
    }
    return entry;
  }
  entry = { views: 0, holders: new Set(), generation: 0, releaseTimer: null };
  threads.set(threadId, entry);
  void watch(client, threadId, entry);
  return entry;
}

/** Unwatches `threadId` once nothing uses it; a quick re-take keeps it. */
function letGo(client: ReinClient, threadId: string, entry: ThreadWatch): void {
  if (entry.views > 0 || entry.holders.size > 0 || entry.releaseTimer) return;
  entry.releaseTimer = setTimeout(() => {
    entry.releaseTimer = null;
    const current = watching.get(client);
    if (current?.threads.get(threadId) !== entry) return;
    if (entry.views > 0 || entry.holders.size > 0) return;
    current.threads.delete(threadId);
    entry.generation += 1;
    // An unwatched list goes stale at once; nothing may act on it later.
    states.get(client)?.delete(threadId);
    if (client.localServers) {
      void client
        .request({ type: "local_servers", request: { type: "unwatch", thread_id: threadId } })
        .catch(() => undefined);
    }
    if (current.threads.size === 0) forget(client);
  }, RELEASE_MS);
}

/**
 * Follows `client`'s list for `threadId` on behalf of a forward: `onView`
 * hears every answer and change. Returns the release.
 */
export function holdServers(
  client: ReinClient,
  threadId: string,
  onView: (view: LocalServersView) => void,
): () => void {
  const entry = take(client, threadId);
  entry.holders.add(onView);
  // A thread a view already watches has its answer: hear it now.
  const known = latestServers(client, threadId);
  if (known) onView(known);
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    entry.holders.delete(onView);
    letGo(client, threadId, entry);
  };
}

function viewOf(client: ReinClient, threadId: string): () => void {
  const entry = take(client, threadId);
  entry.views += 1;
  return () => {
    entry.views -= 1;
    letGo(client, threadId, entry);
  };
}

function subscribeClient(listener: () => void): () => void {
  return onClientChange(() => listener());
}

/** The client in front, re-rendering when another takes its place. */
export function useFrontClient(): ReinClient {
  return useSyncExternalStore(subscribeClient, getClient, getClient);
}

/**
 * The servers of `threadId` on the computer in front; `null` asks for none.
 * Watching starts with the first view that asks and stops after the last; a
 * new client in front is asked for its own list.
 */
export function useThreadServers(threadId: string | null): ServersState | null {
  const client = useFrontClient();
  useEffect(() => {
    if (!threadId) return;
    return viewOf(client, threadId);
  }, [client, threadId]);
  return useSyncExternalStore(
    subscribe,
    () => (threadId ? stateOf(client, threadId) : null),
    () => null,
  );
}

/** Test seam: the threads `client` watches. */
export function watchedThreads(client: ReinClient): string[] {
  return [...(watching.get(client)?.threads.keys() ?? [])];
}

/** Test seam: forget every watch and answer. */
export function resetServersStore(): void {
  for (const client of [...watching.keys()]) forget(client);
}
