/**
 * The devices of the computer in front (ADR-153): its simulators, emulators
 * and Android phones, the tools it found, and its Labs switches.
 *
 * Nothing is pushed for the list itself: the Device tab lists again a few
 * seconds after each listing finishes while it is open (a device starting or
 * being unplugged shows up within one tick) and not at all while it is
 * closed. One listing runs per client at a time, and every caller shares its
 * answer: a slow `adb` delays the list, it never discards it.
 *
 * The Labs switches never come from a listing, which can take seconds and
 * would be stale by the time it ends. They are read and saved on their own
 * (`settings`, `set_settings`, answered at once) and pushed on every change
 * (`devices_enabled`), each with the daemon's number for that change, so an
 * older answer never undoes a newer one (see `ReinClient.noteDevicesSwitches`).
 *
 * When the page was hidden, the list is old: an emulator serial may have
 * been reused by another AVD meanwhile. `current` is false from then until a
 * listing that started after the page showed again finishes.
 */

import { useEffect, useSyncExternalStore } from "react";
import type {
  DeviceInput,
  DevicesSettingsView,
  DevicesView,
  ProtoError,
  ResponseBody,
} from "@/gen";
import type { DevicesSwitches, ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient, onClientChange } from "@/lib/store/appStore";

export type DevicesState = {
  status: "loading" | "ready" | "error";
  view: DevicesView | null;
  error: ProtoError | null;
  /** Device ids with a start or stop under way. */
  pending: ReadonlySet<string>;
  /** False while the list may be older than the page's last return from hidden. */
  current: boolean;
};

const LOADING: DevicesState = {
  status: "loading",
  view: null,
  error: null,
  pending: new Set(),
  current: true,
};

/** What Settings → Labs → Devices needs beside the switches themselves. */
export type DevicesLabsState = {
  /** Whether this connection may change the switches; `null` until read. */
  editable: boolean | null;
  /** Why the switches could not be read. */
  error: ProtoError | null;
};

const LABS_UNREAD: DevicesLabsState = { editable: null, error: null };
const labs = new WeakMap<ReinClient, DevicesLabsState>();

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
  // The switches are left alone: they come with their own revision.
  patch(client, { status: "ready", view, error: null });
}

function applySettings(client: ReinClient, settings: DevicesSettingsView): void {
  client.noteDevicesSwitches({
    enabled: settings.enabled,
    agent_tools: settings.agent_tools,
    revision: settings.revision,
  });
  labs.set(client, { editable: settings.editable, error: null });
  notify();
}

/** Reads the Labs switches of `client`'s computer, without listing anything. */
export async function loadDevicesSettings(client: ReinClient): Promise<void> {
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "settings" },
    })) as ResponseBody;
    if (answer.type === "devices_settings") applySettings(client, answer.settings);
  } catch (error) {
    labs.set(client, { ...(labs.get(client) ?? LABS_UNREAD), error: toProtoError(error) });
    notify();
  }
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

/**
 * Changes the Labs switches on `client`'s computer. The answer says what
 * they are now. Without one (the link dropped, the request timed out) the
 * switches are read again, so the page shows what really happened.
 */
export async function setDevicesSettings(
  client: ReinClient,
  settings: { enabled?: boolean; agent_tools?: boolean },
): Promise<ProtoError | null> {
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "set_settings", ...settings },
    })) as ResponseBody;
    if (answer.type === "devices_settings") applySettings(client, answer.settings);
    return null;
  } catch (error) {
    void loadDevicesSettings(client);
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
 * The Labs switches of `client`'s computer, read when first needed and on
 * every new session, and whether this connection may change them.
 */
export function useDevicesSettings(
  client: ReinClient,
): DevicesLabsState & { switches: DevicesSwitches | null } {
  const switches = useSyncExternalStore(
    (listener) => client.onDevicesSwitchesChanged(() => listener()),
    () => client.devicesSwitches,
    () => client.devicesSwitches,
  );
  const enabled = useDevicesEnabled(client);
  const state = useSyncExternalStore(
    subscribe,
    () => labs.get(client) ?? LABS_UNREAD,
    () => LABS_UNREAD,
  );
  // Read again whenever a session forgot them (`switches` back to null).
  useEffect(() => {
    if (enabled !== null && switches === null) void loadDevicesSettings(client);
  }, [client, enabled, switches]);
  return { ...state, switches };
}

function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/**
 * `client`'s devices, listed now and again {@link DEVICES_POLL_MS} after each
 * listing finishes while `live` (the tab is open) and the page is visible.
 * When the page shows again it lists at once, and `current` stays false
 * until that listing is in.
 */
export function useDevices(client: ReinClient, live = true): DevicesState {
  useEffect(() => {
    if (!live) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const tick = async () => {
      timer = null;
      if (!hidden()) await refreshDevices(client);
      if (!stopped) timer = setTimeout(() => void tick(), DEVICES_POLL_MS);
    };
    const onVisibility = () => {
      if (hidden()) {
        if (stateOf(client).current) patch(client, { current: false });
        return;
      }
      const reset = resets.get(client) ?? 0;
      void refreshDevices(client, { fresh: true }).then(() => {
        if (!stopped && !hidden() && (resets.get(client) ?? 0) === reset) {
          patch(client, { current: true });
        }
      });
    };
    void tick();
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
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
  labs.delete(client);
  scans.delete(client);
  rescans.delete(client);
  resets.set(client, (resets.get(client) ?? 0) + 1);
  notify();
}
