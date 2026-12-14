/**
 * The devices of the computer in front (ADR-153): its simulators, emulators
 * and Android phones, the tools it found, and its Labs switches.
 *
 * Nothing is pushed for the list itself: the Device tab lists again every few
 * seconds while it is open (a device starting or being unplugged shows up
 * within one tick) and not at all while it is closed. The Labs switch is
 * pushed (`devices_enabled`), so the tab appears and goes without a reload.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { DeviceInput, DevicesView, ProtoError, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient, onClientChange } from "@/lib/store/appStore";

export type DevicesState = {
  status: "loading" | "ready" | "error";
  view: DevicesView | null;
  error: ProtoError | null;
  /** Device ids with a start or stop under way. */
  pending: ReadonlySet<string>;
};

const LOADING: DevicesState = { status: "loading", view: null, error: null, pending: new Set() };

/** How often an open Device tab lists again. */
export const DEVICES_POLL_MS = 4000;

const states = new WeakMap<ReinClient, DevicesState>();
const listeners = new Set<() => void>();
/** Counts list requests per client, so a late answer never overwrites a newer one. */
const generations = new WeakMap<ReinClient, number>();

function notify(): void {
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function stateOf(client: ReinClient): DevicesState {
  return states.get(client) ?? LOADING;
}

function patch(client: ReinClient, next: Partial<DevicesState>): void {
  states.set(client, { ...stateOf(client), ...next });
  notify();
}

function applyView(client: ReinClient, view: DevicesView): void {
  patch(client, { status: "ready", view, error: null });
  client.noteDevicesEnabled(view.enabled);
}

/** Lists the devices of `client`'s computer again. */
export async function refreshDevices(client: ReinClient): Promise<void> {
  const mine = (generations.get(client) ?? 0) + 1;
  generations.set(client, mine);
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "list" },
    })) as ResponseBody;
    if (generations.get(client) !== mine || answer.type !== "devices") return;
    applyView(client, answer.view);
  } catch (error) {
    if (generations.get(client) !== mine) return;
    // A failed refresh keeps the last list on screen and says why.
    patch(client, {
      status: stateOf(client).view ? "ready" : "error",
      error: toProtoError(error),
    });
  }
}

async function withPending(client: ReinClient, id: string, run: () => Promise<unknown>) {
  const pending = new Set(stateOf(client).pending);
  pending.add(id);
  patch(client, { pending, error: null });
  try {
    await run();
  } catch (error) {
    patch(client, { error: toProtoError(error) });
  } finally {
    const after = new Set(stateOf(client).pending);
    after.delete(id);
    patch(client, { pending: after });
    void refreshDevices(client);
  }
}

/** Starts an AVD or boots a Simulator. */
export function startDevice(client: ReinClient, deviceId: string): Promise<void> {
  return withPending(client, deviceId, () =>
    client.request({ type: "devices", request: { type: "start", device_id: deviceId } }),
  );
}

/** Stops a running emulator or Simulator. */
export function stopDevice(client: ReinClient, deviceId: string): Promise<void> {
  return withPending(client, deviceId, () =>
    client.request({ type: "devices", request: { type: "stop", device_id: deviceId } }),
  );
}

/** Sends one input; a refusal comes back as the error to show. */
export async function sendDeviceInput(
  client: ReinClient,
  deviceId: string,
  input: DeviceInput,
): Promise<ProtoError | null> {
  try {
    await client.request({
      type: "devices",
      request: { type: "input", device_id: deviceId, input },
    });
    return null;
  } catch (error) {
    return toProtoError(error);
  }
}

/** Changes the Labs switches on `client`'s computer. */
export async function setDevicesSettings(
  client: ReinClient,
  settings: { enabled?: boolean; agent_tools?: boolean },
): Promise<ProtoError | null> {
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "set_settings", ...settings },
    })) as ResponseBody;
    if (answer.type === "devices") applyView(client, answer.view);
    return null;
  } catch (error) {
    return toProtoError(error);
  }
}

function subscribeClient(listener: () => void): () => void {
  return onClientChange(() => listener());
}

/** The client in front, re-rendering when another takes its place. */
export function useFrontClient(): ReinClient {
  return useSyncExternalStore(subscribeClient, getClient, getClient);
}

/**
 * The Labs → Devices switch of `client`'s computer: `true`, `false`, or
 * `null` for a computer without the device hub.
 */
export function useDevicesEnabled(client: ReinClient): boolean | null {
  return useSyncExternalStore(
    (listener) => client.onDevicesChanged(() => listener()),
    () => client.devices,
    () => client.devices,
  );
}

/**
 * `client`'s devices, listed now and every {@link DEVICES_POLL_MS} while
 * `live` (the tab is open and the page visible).
 */
export function useDevices(client: ReinClient, live = true): DevicesState {
  useEffect(() => {
    if (!live) return;
    void refreshDevices(client);
    const timer = setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      void refreshDevices(client);
    }, DEVICES_POLL_MS);
    return () => clearInterval(timer);
  }, [client, live]);
  return useSyncExternalStore(
    subscribe,
    () => stateOf(client),
    () => LOADING,
  );
}

/** Test seam: forget `client`'s list. */
export function resetDevicesStore(client: ReinClient): void {
  states.delete(client);
  generations.delete(client);
  notify();
}
