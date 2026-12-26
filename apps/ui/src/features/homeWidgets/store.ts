/**
 * The phone home-screen widgets each computer's agents keep (ADR-276).
 *
 * A daemon owns its list. This follows every connected computer's: it reads
 * the list after each connect and applies the pushes in between. What a
 * computer that is asleep said last stays, so its widgets do not vanish from
 * the home screen; it goes when the person signs out, removes or switches off
 * that computer, or it refuses this device.
 */

import { useSyncExternalStore } from "react";
import type { HomeWidget, HomeWidgetsView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { type AppState, clientFor, connectedMachines, getState, store } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";

/** What one computer said, and when this device last heard it. */
export type HeardWidgets = { widgets: HomeWidget[]; heardAt: number };
export type HomeWidgetsState = Readonly<Record<MachineKey, HeardWidgets>>;

let heard: HomeWidgetsState = {};
const listeners = new Set<() => void>();

function set(next: HomeWidgetsState): void {
  heard = next;
  for (const listener of [...listeners]) listener();
}

export function getHomeWidgets(): HomeWidgetsState {
  return heard;
}

export function onHomeWidgetsChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useHomeWidgets(): HomeWidgetsState {
  return useSyncExternalStore(onHomeWidgetsChange, getHomeWidgets, getHomeWidgets);
}

/** Shows what an earlier run of the app heard, under anything heard since. */
export function seedHomeWidgets(saved: HomeWidgetsState): void {
  if (Object.keys(saved).length > 0) set({ ...saved, ...heard });
}

function forget(keys: readonly MachineKey[]): void {
  const gone = keys.filter((key) => key in heard);
  if (gone.length === 0) return;
  set(Object.fromEntries(Object.entries(heard).filter(([key]) => !gone.includes(key))));
}

/** The newest revision each connection said; a reconnect counts afresh. */
const revisions = new WeakMap<ReinClient, number>();
const wired = new WeakSet<ReinClient>();

/**
 * Every connected computer with its client; the one in front may have no key
 * yet. That one comes last: this device's own may be kept in the background
 * meanwhile, and is then the one its key names.
 */
function connections(state: AppState): [MachineKey, ReinClient][] {
  const keys: (MachineKey | null)[] = connectedMachines(state);
  if (state.focus === null) keys.push(null);
  return keys.flatMap((key) => {
    const client = clientFor(key);
    return client ? [[key ?? LOCAL_MACHINE, client] as [MachineKey, ReinClient]] : [];
  });
}

function take(app: ReinClient, view: HomeWidgetsView): void {
  if (view.revision < (revisions.get(app) ?? 0)) return;
  // A computer released while its answer was on the way is not kept again.
  const key = connections(getState()).find(([, client]) => client === app)?.[0];
  if (key === undefined) return;
  revisions.set(app, view.revision);
  set({ ...heard, [key]: { widgets: view.widgets, heardAt: Date.now() } });
}

async function read(app: ReinClient): Promise<void> {
  try {
    const answer = await app.request({ type: "home_widgets", request: { type: "list" } });
    take(app, answer.view);
  } catch (error) {
    // An older daemon keeps none. Any other failure leaves what is known;
    // the next connect reads again.
    if (toProtoError(error).code === "unsupported") take(app, { revision: 0, widgets: [] });
  }
}

function wire(app: ReinClient): void {
  if (wired.has(app)) return;
  wired.add(app);
  app.onHomeWidgets((view) => take(app, view));
  app.onReady(() => {
    revisions.delete(app);
    void read(app);
  });
  void read(app);
}

/** The computers that refuse this device now (a revoked pairing or token). */
function refusing(state: AppState): MachineKey[] {
  const refused = (connection: AppState["connection"]) =>
    connection.status === "offline" &&
    (connection.error?.code === "unauthorized" || connection.error?.code === "forbidden");
  const keys = Object.entries(state.elsewhere)
    .filter(([, slice]) => refused(slice.connection))
    .map(([key]) => key);
  if (refused(state.connection)) keys.push(state.focus ?? LOCAL_MACHINE);
  return keys;
}

let following = false;

/** Follows every connected computer from now on. Safe to call again. */
export function followHomeWidgets(): void {
  if (following) return;
  following = true;
  let before = getState().machines;
  const check = () => {
    const state = getState();
    for (const [, client] of connections(state)) wire(client);
    if (state.machines !== before) {
      forget(Object.keys(before).filter((key) => !(key in state.machines)));
      before = state.machines;
    }
    forget(refusing(state));
  };
  store.subscribe(check);
  check();
}

/** Removes a widget on the computer that keeps it. Throws its refusal. */
export async function removeHomeWidget(machine: MachineKey, id: string): Promise<void> {
  const app = connections(getState()).find(([key]) => key === machine)?.[1];
  if (!app) throw new ReinRequestError(clientProto("internal", "notConnected"));
  const answer = await app.request({ type: "home_widgets", request: { type: "remove", id } });
  take(app, answer.view);
}
