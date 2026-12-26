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
 * Emulator identities are confirmed per client and session. An emulator
 * serial can be reused by another AVD while nobody looks, so when the page
 * hides or shows, the Device tab closes, the connection ends or another
 * computer comes to the front, the identities in the cached list are no
 * longer trusted (`confirmed` turns false). Only a listing that began after
 * that and succeeded confirms them again; a failed one does not. Everything
 * that targets an emulator (its watch, screen input, the tool bar's keys,
 * Rotate and Stop) waits for that, through {@link emulatorConfirmed}.
 * A listing confirms only while a Device tab is open for all of it, so one
 * that a start or stop set off after the tab closed confirms nothing, and
 * no follow-up listing starts while no tab is open.
 */

import { useEffect, useSyncExternalStore } from "react";
import type {
  DeviceHostConfig,
  DeviceInput,
  DeviceProviderEntry,
  DeviceProviderSetup,
  DeviceSummary,
  DevicesSettingsView,
  DevicesView,
  ProtoError,
  ResponseBody,
  ThreadId,
} from "@/gen";
import type { DevicePanelChange, DevicesSwitches, ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { getClient, getState, onClientChange, setPanelTab } from "@/lib/store/appStore";

export type DevicesState = {
  status: "loading" | "ready" | "error";
  view: DevicesView | null;
  error: ProtoError | null;
  /** Device ids with a start or stop under way. */
  pending: ReadonlySet<string>;
  /**
   * Whether the emulators' identities in `view` are confirmed: a listing that
   * began after the last invalidation succeeded.
   */
  confirmed: boolean;
};

const LOADING: DevicesState = {
  status: "loading",
  view: null,
  error: null,
  pending: new Set(),
  confirmed: false,
};

/** What Settings → Labs → Devices needs beside the switches themselves. */
export type DevicesLabsState = {
  /** Whether this connection may change the switches; `null` until read. */
  editable: boolean | null;
  /** Why the switches could not be read. */
  error: ProtoError | null;
  /**
   * The computers it reaches devices on over SSH; `null` for a connection
   * that may not change them, and from an older daemon.
   */
  hosts: DeviceHostConfig[] | null;
  /** The Expo accounts and Simlock pools it uses devices of, as `hosts`. */
  providers: DeviceProviderEntry[] | null;
};

const LABS_UNREAD: DevicesLabsState = {
  editable: null,
  error: null,
  hosts: null,
  providers: null,
};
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
/** Bumped by every invalidation of emulator identities. */
const epochs = new WeakMap<ReinClient, number>();
/** The epoch the listing under way began in. */
const scanEpochs = new WeakMap<ReinClient, number>();
/** Clients whose session end this store follows. */
const tracked = new WeakSet<ReinClient>();
/** How many Device tabs are open for each client. */
const panels = new WeakMap<ReinClient, number>();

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

function epochOf(client: ReinClient): number {
  return epochs.get(client) ?? 0;
}

/**
 * Stops trusting the emulator identities `client` has cached, until a
 * listing that begins after this call succeeds.
 */
export function invalidateDevices(client: ReinClient): void {
  epochs.set(client, epochOf(client) + 1);
  if (stateOf(client).confirmed) patch(client, { confirmed: false });
}

function panelOpen(client: ReinClient): boolean {
  return (panels.get(client) ?? 0) > 0;
}

/**
 * Marks a Device tab open for `client` until the returned function runs.
 * Opening the first one invalidates the identities, so whatever listing is
 * under way (it began while no tab was open) confirms nothing and the tab
 * gets a listing of its own; closing invalidates them as well.
 */
export function openDevicesPanel(client: ReinClient): () => void {
  const open = panels.get(client) ?? 0;
  panels.set(client, open + 1);
  if (open === 0) invalidateDevices(client);
  let closed = false;
  return () => {
    if (closed) return;
    closed = true;
    panels.set(client, Math.max(0, (panels.get(client) ?? 1) - 1));
    invalidateDevices(client);
  };
}

/**
 * Follows `client`'s connection: a session end invalidates the emulator
 * identities and forgets whether this connection may edit the switches.
 */
function track(client: ReinClient): void {
  if (tracked.has(client)) return;
  tracked.add(client);
  client.onSessionEnd(() => {
    invalidateDevices(client);
    const known = labs.get(client);
    if (known && known.editable !== null) {
      labs.set(client, { ...known, editable: null, hosts: null, providers: null });
      notify();
    }
  });
}

/**
 * Whether input, Stop or a watch may target `device` now. A device known by
 * its serial alone (a phone, a Simulator) always may; an emulator only once
 * its identity is confirmed. Read at the moment of sending, so a connection
 * that just ended blocks it before the view re-renders.
 */
export function emulatorConfirmed(
  client: ReinClient,
  device: { kind: DeviceSummary["kind"] },
): boolean {
  return device.kind !== "emulator" || stateOf(client).confirmed;
}

function applyView(client: ReinClient, view: DevicesView, confirmed: boolean): void {
  // The switches are left alone: they come with their own revision.
  patch(client, {
    status: "ready",
    view,
    error: null,
    ...(confirmed ? { confirmed: true } : {}),
  });
}

function applySettings(client: ReinClient, settings: DevicesSettingsView): void {
  client.noteDevicesSwitches({
    enabled: settings.enabled,
    agent_tools: settings.agent_tools,
    revision: settings.revision,
  });
  labs.set(client, {
    editable: settings.editable,
    error: null,
    hosts: settings.hosts ?? null,
    providers: settings.providers ?? null,
  });
  notify();
}

/** The settings read under way for each client. */
const settingsReads = new WeakMap<ReinClient, Promise<void>>();

/**
 * Reads the Labs switches of `client`'s computer, without listing anything.
 * A read already under way answers this call too.
 */
export function loadDevicesSettings(client: ReinClient): Promise<void> {
  const running = settingsReads.get(client);
  if (running) return running;
  const read = readDevicesSettings(client).finally(() => {
    if (settingsReads.get(client) === read) settingsReads.delete(client);
  });
  settingsReads.set(client, read);
  return read;
}

async function readDevicesSettings(client: ReinClient): Promise<void> {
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
  const epoch = epochOf(client);
  // Closing the tab invalidates, so open now and the same epoch at the end
  // means a tab was open for the whole listing.
  const watched = panelOpen(client);
  try {
    const answer = (await client.request({
      type: "devices",
      request: { type: "list" },
    })) as ResponseBody;
    if ((resets.get(client) ?? 0) !== reset || answer.type !== "devices") return;
    // Only a listing that began after the last invalidation, with a tab open
    // throughout, confirms.
    applyView(client, answer.view, watched && epochOf(client) === epoch);
  } catch (error) {
    if ((resets.get(client) ?? 0) !== reset) return;
    // A failed refresh keeps the last list on screen and says why; it
    // confirms nothing.
    patch(client, {
      status: stateOf(client).view ? "ready" : "error",
      error: toProtoError(error),
    });
  }
}

function startScan(client: ReinClient): Promise<void> {
  track(client);
  scanEpochs.set(client, epochOf(client));
  const run = scan(client).finally(() => {
    if (scans.get(client) === run) scans.delete(client);
  });
  scans.set(client, run);
  return run;
}

/**
 * Lists the devices of `client`'s computer again. A listing already under
 * way answers this call too, unless it began before the emulator identities
 * were last invalidated; with `fresh`, the answer comes from a listing that
 * starts after this call, such as after a start or stop.
 */
export function refreshDevices(
  client: ReinClient,
  options: { fresh?: boolean } = {},
): Promise<void> {
  const running = scans.get(client);
  if (!running) return startScan(client);
  const stale = scanEpochs.get(client) !== epochOf(client);
  if (!options.fresh && !stale) return running;
  const queued = rescans.get(client);
  if (queued) return queued;
  const next = running.then(() => {
    rescans.delete(client);
    const current = scans.get(client);
    if (current) return current;
    // The tab closed meanwhile: its next opening lists for itself.
    return panelOpen(client) ? startScan(client) : undefined;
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
    // With the tab closed, its next opening lists for itself.
    if (panelOpen(client)) void refreshDevices(client, { fresh: true });
  }
}

/** Starts an AVD or boots a Simulator. */
export function startDevice(client: ReinClient, deviceId: string): Promise<void> {
  return withPending(client, deviceId, () =>
    client.request({ type: "devices", request: { type: "start", device_id: deviceId } }),
  );
}

/**
 * Starts a cloud device that is billed, once the person agreed to pay for
 * `approvedMinutes` of it.
 */
export function startBilledDevice(
  client: ReinClient,
  deviceId: string,
  approvedMinutes: number,
): Promise<void> {
  return withPending(client, deviceId, () =>
    client.request({
      type: "devices",
      request: { type: "start_billed", device_id: deviceId, approved_minutes: approvedMinutes },
    }),
  );
}

/** Stops a running emulator or Simulator, or gives a cloud or pool device back. */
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

/** Sends a change of the device hosts or providers; the answer says what they are now. */
async function changeHosts(
  client: ReinClient,
  request:
    | { type: "save_host"; label: string; target: string }
    | { type: "remove_host"; id: string }
    | {
        type: "save_provider";
        id?: string;
        label: string;
        setup: DeviceProviderSetup;
        token?: string;
      }
    | { type: "remove_provider"; id: string },
): Promise<ProtoError | null> {
  try {
    const answer = (await client.request({ type: "devices", request })) as ResponseBody;
    if (answer.type === "devices_settings") applySettings(client, answer.settings);
    if (panelOpen(client)) void refreshDevices(client, { fresh: true });
    return null;
  } catch (error) {
    void loadDevicesSettings(client);
    return toProtoError(error);
  }
}

/** Adds a computer whose devices `client`'s computer reaches over SSH. */
export function addDeviceHost(
  client: ReinClient,
  host: { label: string; target: string },
): Promise<ProtoError | null> {
  return changeHosts(client, { type: "save_host", ...host });
}

/** Removes a device host; its devices keep running. */
export function removeDeviceHost(client: ReinClient, id: string): Promise<ProtoError | null> {
  return changeHosts(client, { type: "remove_host", id });
}

/** Adds an Expo account or Simlock pool, or changes the one `id` names. */
export function saveDeviceProvider(
  client: ReinClient,
  provider: { id?: string; label: string; setup: DeviceProviderSetup; token?: string },
): Promise<ProtoError | null> {
  return changeHosts(client, { type: "save_provider", ...provider });
}

/** Removes a provider; the computer gives its devices back. */
export function removeDeviceProvider(client: ReinClient, id: string): Promise<ProtoError | null> {
  return changeHosts(client, { type: "remove_provider", id });
}

/** What each thread's agent last asked its Device tab to show, or to stop showing. */
const panelChanges = new WeakMap<ReinClient, Map<ThreadId, DevicePanelChange>>();

/** Records an agent's request, and brings the Device tab up when its thread is in front. */
export function noteDevicePanel(client: ReinClient, change: DevicePanelChange): void {
  const changes = panelChanges.get(client) ?? new Map<ThreadId, DevicePanelChange>();
  changes.set(change.threadId, change);
  panelChanges.set(client, changes);
  notify();
  if (!change.open) return;
  // A device that just started may not be in the cached list.
  if (panelOpen(client)) void refreshDevices(client, { fresh: true });
  const route = getState().ui.route;
  if (client === getClient() && route.kind === "thread" && route.threadId === change.threadId) {
    setPanelTab("device");
  }
}

/**
 * The newest request of `threadId`'s agent, for its Device tab; `null` before
 * any this session. Each request is a new object.
 */
export function useDevicePanelChange(
  client: ReinClient,
  threadId: ThreadId,
): DevicePanelChange | null {
  const read = () => panelChanges.get(client)?.get(threadId) ?? null;
  return useSyncExternalStore(subscribe, read, read);
}

/** Follows the agents' device requests of the computer in front, from start-up on. */
export function startDevicePanelWatch(): () => void {
  let stop: (() => void) | null = null;
  const follow = (client: ReinClient) => {
    stop?.();
    stop = client.onDevicePanel((change) => noteDevicePanel(client, change));
  };
  follow(getClient());
  const off = onClientChange(follow);
  return () => {
    off();
    stop?.();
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
  useEffect(() => track(client), [client]);
  // Read whenever this session does not know them, or does not know whether
  // it may change them: a push carries the switches but not that.
  // Both are dependencies, so a session that forgets either reads again.
  const editable = state.editable;
  useEffect(() => {
    if (enabled !== null && (switches === null || editable === null)) {
      void loadDevicesSettings(client);
    }
  }, [client, enabled, switches, editable]);
  return { ...state, switches };
}

function hidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/**
 * `client`'s devices, listed now and again {@link DEVICES_POLL_MS} after each
 * listing finishes while `live` (the tab is open) and the page is visible.
 * Hiding or showing the page, closing the tab, a connection's end and
 * another computer coming to the front invalidate the emulator identities;
 * showing the page and a new handshake list again at once.
 */
export function useDevices(client: ReinClient, live = true): DevicesState {
  useEffect(() => {
    if (!live) return;
    track(client);
    const close = openDevicesPanel(client);
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const tick = async () => {
      timer = null;
      if (!hidden()) await refreshDevices(client);
      if (!stopped) timer = setTimeout(() => void tick(), DEVICES_POLL_MS);
    };
    const onVisibility = () => {
      invalidateDevices(client);
      if (!hidden()) void refreshDevices(client);
    };
    const offReady = client.onReady(() => {
      if (!hidden()) void refreshDevices(client);
    });
    void tick();
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      offReady();
      // Closed, or another computer came to the front: whatever is cached
      // for this one is unconfirmed until it is listed again.
      close();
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
  settingsReads.delete(client);
  scans.delete(client);
  rescans.delete(client);
  scanEpochs.delete(client);
  tracked.delete(client);
  panels.delete(client);
  panelChanges.delete(client);
  resets.set(client, (resets.get(client) ?? 0) + 1);
  notify();
}
