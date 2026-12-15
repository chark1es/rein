/**
 * The devices of the computer in front (ADR-153): its simulators, emulators
 * and Android phones, the tools it found, and its Labs switches.
 *
 * Nothing is pushed for the list itself: the Device tab lists again a few
 * seconds after each listing finishes while it is open (a device starting or
 * being unplugged shows up within one tick) and not at all while it is
 * closed. One listing runs per client at a time, and every caller shares its
 * answer: a slow `adb` delays the list, it never discards it. The Labs switch
 * is pushed (`devices_enabled`), so the tab appears and goes without a reload.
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

/** How long an open Device tab waits after one listing before the next. */
export const DEVICES_POLL_MS = 4000;

const states = new WeakMap<ReinClient, DevicesState>();
const listeners = new Set<() => void>();
/** The listing under way for each client, shared by every caller. */
const scans = new WeakMap<ReinClient, Promise<void>>();
/** A caller needs a listing that starts after the one under way (a start or stop just ran). */
const rescans = new WeakMap<ReinClient, Promise<void>>();
/** Bumped by a reset, so a listing from before it is dropped. */
const resets = new WeakMap<ReinClient, number>();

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

async function scan(client: ReinClient): Promise<void> {
  const reset = resets.get(client) ?? 0;
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "list" },
    })) as ResponseBody;
    if ((resets.get(client) ?? 0) !== reset || answer.type !== "devices") return;
    applyView(client, answer.view);
  } catch (error) {
    if ((resets.get(client) ?? 0) !== reset) return;
    // A failed refresh keeps the last list on screen and says why.
    patch(client, {
      status: stateOf(client).view ? "ready" : "error",
      error: toProtoError(error),
    });
  }
}

function startScan(client: ReinClient): Promise<void> {
  const run = scan(client).finally(() => {
    if (scans.get(client) === run) scans.delete(client);
  });
  scans.set(client, run);
  return run;
}

/**
 * Lists the devices of `client`'s computer again. A listing already under
 * way answers this call too; with `fresh`, the answer comes from a listing
 * that starts after this call, such as after a start or stop.
 */
export function refreshDevices(
  client: ReinClient,
  options: { fresh?: boolean } = {},
): Promise<void> {
  const running = scans.get(client);
  if (!running) return startScan(client);
  if (!options.fresh) return running;
  const queued = rescans.get(client);
  if (queued) return queued;
  const next = running.then(() => {
    rescans.delete(client);
    return scans.get(client) ?? startScan(client);
  });
  rescans.set(client, next);
  return next;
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
    void refreshDevices(client, { fresh: true });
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
 * `client`'s devices, listed now and again {@link DEVICES_POLL_MS} after each
 * listing finishes while `live` (the tab is open) and the page is visible.
 */
export function useDevices(client: ReinClient, live = true): DevicesState {
  useEffect(() => {
    if (!live) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const tick = async () => {
      timer = null;
      if (typeof document === "undefined" || document.visibilityState !== "hidden") {
        await refreshDevices(client);
      }
      if (!stopped) timer = setTimeout(() => void tick(), DEVICES_POLL_MS);
    };
    void tick();
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
    };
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
  scans.delete(client);
  rescans.delete(client);
  resets.set(client, (resets.get(client) ?? 0) + 1);
  notify();
}
