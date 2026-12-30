/**
 * The daemon's direct network listener and one-time direct pairings.
 *
 * The daemon owns the socket and the pairing secret; this module only mirrors
 * its answers for Settings. Every request is admin-scoped, so it is also the
 * place that reports a bind failure without pretending the listener is up.
 */

import { useSyncExternalStore } from "react";

import type { DirectDevice, PairScope } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";

import { ownDaemonClient } from "./ownDaemon";

/** What another device on this network would dial. */
export type NetworkAccessView = {
  enabled: boolean;
  listening: boolean;
  port: number;
  addresses: string[];
  error: string | null;
};

/** A `DirectPairingOffer` with the expiry as wall-clock milliseconds. */
export type DirectPairingView = {
  uri: string;
  expiresAt: number;
  addresses: string[];
  scopes: PairScope[];
};

export type NetworkAccessState = {
  access: NetworkAccessView | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
  offer: DirectPairingView | null;
  creating: boolean;
  offerError: string | null;
  /** Devices paired directly with this computer; `null` until loaded. */
  devices: DirectDevice[] | null;
  /** Key of the device whose revoke is in flight. */
  revoking: string | null;
  devicesError: string | null;
};

const initialState: NetworkAccessState = {
  access: null,
  loading: false,
  saving: false,
  error: null,
  offer: null,
  creating: false,
  offerError: null,
  devices: null,
  revoking: null,
  devicesError: null,
};

let state: NetworkAccessState = initialState;
const listeners = new Set<() => void>();

function update(patch: Partial<NetworkAccessState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

function describe(error: unknown): string {
  return toProtoError(error).message;
}

/**
 * The client of this desktop's own daemon, proven by `ownDaemonClient`
 * (ADR-142); null when it is not. Every request here is about this computer
 * and goes to it alone: never to a direct pairing that is this device's way
 * in, a computer added over SSH, or one on the account in front.
 */
export function localClient(): ReinClient | null {
  return ownDaemonClient();
}

export function getNetworkAccessState(): NetworkAccessState {
  return state;
}

export function subscribeNetworkAccess(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Re-renders the caller when any part of the listener state changes. */
export function useNetworkAccess(): NetworkAccessState {
  return useSyncExternalStore(subscribeNetworkAccess, getNetworkAccessState, getNetworkAccessState);
}

/** Clears the store between tests. */
export function resetNetworkAccessStoreForTests(): void {
  state = initialState;
  listeners.clear();
  inFlight = null;
}

let inFlight: Promise<void> | null = null;

/** Reads the setting and its current addresses once per mount. */
export function loadNetworkAccess(): Promise<void> {
  if (inFlight) return inFlight;
  const client = localClient();
  if (!client) return Promise.resolve();
  inFlight = (async () => {
    update({ loading: true, error: null });
    try {
      const response = await client.request({ type: "get_network_access" });
      if (response.type === "network_access") {
        update({
          loading: false,
          access: {
            enabled: response.enabled,
            listening: response.listening,
            port: response.port,
            addresses: response.addresses,
            error: response.error,
          },
        });
      } else {
        update({ loading: false });
      }
    } catch (error) {
      update({ loading: false, error: describe(error) });
    } finally {
      inFlight = null;
    }
  })();
  return inFlight;
}

/** Turns the dedicated network listener on or off. */
export async function setNetworkAccess(enabled: boolean): Promise<boolean> {
  const client = localClient();
  if (!client) return false;
  update({ saving: true, error: null });
  try {
    const response = await client.request({ type: "set_network_access", enabled });
    if (response.type !== "network_access") {
      update({ saving: false });
      return false;
    }
    const patch: Partial<NetworkAccessState> = {
      saving: false,
      access: {
        enabled: response.enabled,
        listening: response.listening,
        port: response.port,
        addresses: response.addresses,
        error: response.error,
      },
    };
    // Turning the listener off also closes the daemon's pairing window.
    if (!response.enabled) patch.offer = null;
    update(patch);
    return true;
  } catch (error) {
    update({ saving: false, error: describe(error) });
    return false;
  }
}

/**
 * Opens a one-time QR for another device.
 *
 * The daemon grants `view` and `approve` when no scopes are asked for. Every
 * new offer replaces the previous one, because only one secret can be armed at
 * a time.
 */
export async function createDirectPairing(scopes: PairScope[]): Promise<DirectPairingView | null> {
  const client = localClient();
  if (!client) return null;
  update({ creating: true, offerError: null });
  try {
    const response = await client.request({
      type: "create_direct_pairing",
      scopes,
      label: null,
    });
    if (response.type !== "direct_pairing_offer") {
      update({ creating: false });
      return null;
    }
    const offer: DirectPairingView = {
      uri: response.uri,
      expiresAt: response.expires_at * 1_000,
      addresses: response.addresses,
      scopes: response.scopes,
    };
    update({ creating: false, offer });
    return offer;
  } catch (error) {
    update({ creating: false, offerError: describe(error) });
    return null;
  }
}

// An older list request must not put back a device that has since been removed.
let deviceListVersion = 0;

/** Reads the devices paired directly with this computer. */
export async function loadDirectDevices(removalError: string | null = null): Promise<void> {
  const client = localClient();
  if (!client) return;
  const version = ++deviceListVersion;
  try {
    const response = await client.request({ type: "list_direct_devices" });
    if (version === deviceListVersion && response.type === "direct_devices") {
      update({ devices: response.devices, devicesError: removalError });
    }
  } catch (error) {
    if (version === deviceListVersion) update({ devicesError: removalError ?? describe(error) });
  }
}

/**
 * Removes a directly paired device. The daemon drops its key and ends its
 * live sessions, so it has to pair again to come back.
 */
export async function revokeDirectDevice(key: string): Promise<boolean> {
  const client = localClient();
  if (!client) return false;
  update({ revoking: key, devicesError: null });
  try {
    const response = await client.request({ type: "revoke_direct_device", key });
    deviceListVersion++;
    update({
      revoking: null,
      devices:
        response.type === "direct_devices"
          ? response.devices
          : (state.devices ?? []).filter((device) => device.key !== key),
    });
    return true;
  } catch (error) {
    // A save can fail after the daemon already removed the device in memory.
    // Keep the original error even if the list refresh itself fails.
    const message = describe(error);
    update({ devicesError: message });
    void loadNetworkAccess();
    await loadDirectDevices(message);
    if (state.revoking === key) update({ revoking: null });
    return false;
  }
}

/** Closes the open pairing window and hides its QR. */
export async function cancelDirectPairing(): Promise<void> {
  update({ offer: null, offerError: null });
  const client = localClient();
  if (!client) return;
  try {
    await client.request({ type: "cancel_direct_pairing" });
  } catch (error) {
    update({ offerError: describe(error) });
  }
}
