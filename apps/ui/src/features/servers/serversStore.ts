/**
 * The dev servers of the thread on screen (ADR-139).
 *
 * The view never polls: it asks the computer in front to watch one thread,
 * and the daemon pushes `local_servers_changed` while that thread's list
 * changes. Only one thread is watched at a time (the one whose panel is
 * open); a reconnect or a new connection watches it again, and when no panel
 * shows servers the watch is dropped so the computer stops scanning.
 *
 * Answers belong to the client they came from. Switching computers ends the
 * old client's watch (so its daemon stops scanning) and never shows its list
 * under the new one; the views then ask the new computer for their own
 * thread.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { LocalServersView, ProtoError, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientSource, toProtoError } from "@/lib/client/errors";
import { onLocalServersFrame } from "@/lib/client/frames";
import { clientMachineKey, getClient, onClientChange } from "@/lib/store/appStore";
import { stopAllForwards, stopGoneForwards } from "./openServer";

export type ServersState = {
  status: "loading" | "ready" | "unsupported" | "error";
  view: LocalServersView | null;
  error: ProtoError | null;
};

const LOADING: ServersState = { status: "loading", view: null, error: null };

/** Each thread's answer, with the client it came from. */
let states = new Map<string, { client: ReinClient; state: ServersState }>();
const listeners = new Set<() => void>();

function set(client: ReinClient, threadId: string, state: ServersState): void {
  states = new Map(states).set(threadId, { client, state });
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** `threadId`'s answer from the client in front, if it has one. */
function stateOf(threadId: string): ServersState {
  const entry = states.get(threadId);
  return entry && entry.client === getClient() ? entry.state : LOADING;
}

/** The thread being watched, how many views want it, and the client it is on. */
let watched: { threadId: string; refs: number; client: ReinClient; offReady: () => void } | null =
  null;
let releaseTimer: ReturnType<typeof setTimeout> | null = null;
/** Counts watch requests, so a late answer never overwrites a newer one. */
let generation = 0;

function applyView(client: ReinClient, view: LocalServersView): void {
  set(client, view.thread_id, { status: "ready", view, error: null });
  stopGoneForwards(
    client,
    view.thread_id,
    view.servers.map((server) => server.port),
  );
  if (view.tunnel !== "available") stopAllForwards(client);
}

async function watch(client: ReinClient, threadId: string): Promise<void> {
  const mine = ++generation;
  const known = states.get(threadId);
  if (known?.client !== client || known.state.status !== "ready") set(client, threadId, LOADING);
  try {
    const answer = (await client.request({
      type: "local_servers",
      request: { type: "watch", thread_id: threadId },
    })) as ResponseBody;
    if (mine !== generation || answer.type !== "local_servers") return;
    applyView(client, answer.view);
  } catch (error) {
    if (mine !== generation) return;
    const proto = toProtoError(error);
    const unsupported = clientSource(proto)?.kind === "localServersUnsupported";
    set(client, threadId, {
      status: unsupported ? "unsupported" : "error",
      view: null,
      error: unsupported ? null : proto,
    });
  }
}

/** Ends the watch, telling its daemon to stop scanning. */
function unwatch(): void {
  if (!watched) return;
  const { client, offReady } = watched;
  watched = null;
  generation += 1;
  offReady();
  if (client.localServers) {
    void client
      .request({ type: "local_servers", request: { type: "watch", thread_id: null } })
      .catch(() => undefined);
  }
}

function startWatching(threadId: string, client: ReinClient, refs: number): void {
  // Every reconnect starts a connection that watches nothing.
  const offReady = client.onReady(() => {
    if (watched?.client === client) void watch(client, watched.threadId);
  });
  watched = { threadId, refs, client, offReady };
  void watch(client, threadId);
}

/** Listens for pushes and client swaps from the first watch on, not at import. */
let hooked = false;
function hook(): void {
  if (hooked) return;
  hooked = true;
  onLocalServersFrame((view, source) => {
    if (!watched || watched.client !== source || watched.threadId !== view.thread_id) return;
    applyView(watched.client, view);
  });
  onClientChange((client) => {
    if (!watched || watched.client === client) return;
    const { threadId, refs, client: before } = watched;
    unwatch();
    // A new client for the same computer (a new pairing or transport) names
    // the same threads: keep watching there. Another computer's thread ids
    // name nothing on this one; its views ask for their own when they
    // re-render.
    const key = clientMachineKey(client);
    if (refs > 0 && key !== null && key === clientMachineKey(before)) {
      startWatching(threadId, client, refs);
    }
    for (const listener of [...listeners]) listener();
  });
}

function acquire(threadId: string): void {
  hook();
  if (releaseTimer) {
    clearTimeout(releaseTimer);
    releaseTimer = null;
  }
  const client = getClient();
  if (watched && watched.threadId === threadId && watched.client === client) {
    watched.refs += 1;
    return;
  }
  if (watched && watched.client !== client) {
    // Another computer's watch: end it there rather than leave it scanning.
    unwatch();
  }
  // On the same computer the new watch replaces the old one in the daemon.
  if (watched) {
    watched.offReady();
    watched = null;
  }
  startWatching(threadId, client, 1);
}

function release(threadId: string): void {
  if (!watched || watched.threadId !== threadId) return;
  watched.refs -= 1;
  if (watched.refs > 0) return;
  // A re-render that drops and takes the same thread keeps its watch.
  releaseTimer = setTimeout(() => {
    releaseTimer = null;
    if (watched && watched.refs <= 0) unwatch();
  }, 250);
}

/**
 * The servers of `threadId` on the computer in front; `null` asks for none.
 * Watching starts with the first view that asks and stops after the last.
 */
export function useThreadServers(threadId: string | null): ServersState | null {
  useEffect(() => {
    if (!threadId) return;
    acquire(threadId);
    return () => release(threadId);
  }, [threadId]);
  return useSyncExternalStore(
    subscribe,
    () => (threadId ? stateOf(threadId) : null),
    () => null,
  );
}

/** Test seam: forget every watch and answer. */
export function resetServersStore(): void {
  if (releaseTimer) clearTimeout(releaseTimer);
  releaseTimer = null;
  watched?.offReady();
  watched = null;
  generation += 1;
  states = new Map();
}
