/**
 * The machine this device is currently connected to.
 *
 * This record is deliberately small and contains no token: it is the
 * non-secret descriptor boot needs synchronously to choose a transport before
 * the async secret store has answered. Tokens stay in `secretStore`.
 *
 * It is the one record of the rein-connect machine in use. The client reads
 * it when it is built (`readBootConfig`), and the remote store follows it
 * through {@link onActiveRemoteChange}, so a write from anywhere (boot's
 * launch links, a hand-off on Add a computer, a pick) reaches both, and the
 * Add screen, the Hosts page and the transport never disagree.
 *
 * Every tab shares it. One left open across another tab's sign-out goes on with
 * a copy of its own ({@link staleActive}) and leaves the stored one alone, which
 * is the next account's by then (ADR-321).
 */

import { kindForEndpoint, normalizeSecureUrl, type PathConfig } from "@/lib/client/secure";
import { signedOutElsewhere } from "@/lib/store/cache/instance";

const ACTIVE_KEY = "rein.remote.active";

export type ActiveRemote = {
  connectUrl: string;
  machineId: string;
  machineName: string;
  /** Daemon X25519 static public key, hex. */
  daemonNoiseKey: string;
  /** Advertised candidates, most preferred first. */
  addresses: string[];
  /** Whether the machine is online according to connect. */
  online: boolean;
  /** Whether a relay path should be attempted. */
  relay: boolean;
};

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** What this tab uses since another one signed this device out; never stored. */
let staleActive: ActiveRemote | null = null;

export function readActiveRemote(): ActiveRemote | null {
  if (signedOutElsewhere()) return staleActive;
  const raw = storage()?.getItem(ACTIVE_KEY);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<ActiveRemote>;
    if (!parsed.machineId || !parsed.daemonNoiseKey || !parsed.connectUrl) return null;
    return {
      connectUrl: parsed.connectUrl,
      machineId: parsed.machineId,
      machineName: parsed.machineName ?? parsed.machineId,
      daemonNoiseKey: parsed.daemonNoiseKey,
      addresses: Array.isArray(parsed.addresses) ? parsed.addresses : [],
      online: parsed.online ?? true,
      relay: parsed.relay ?? true,
    };
  } catch {
    return null;
  }
}

type ActiveListener = (active: ActiveRemote | null) => void;

const listeners = new Set<ActiveListener>();

/**
 * Calls `listener` with the machine in use after every write or clear. The
 * value is the one written, not read back, so a webview that refuses
 * storage still agrees with itself for this page load. Returns the
 * unsubscribe.
 */
export function onActiveRemoteChange(listener: ActiveListener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function announce(active: ActiveRemote | null): void {
  for (const listener of [...listeners]) listener(active);
}

export function writeActiveRemote(active: ActiveRemote): void {
  if (signedOutElsewhere()) {
    staleActive = active;
  } else {
    try {
      storage()?.setItem(ACTIVE_KEY, JSON.stringify(active));
    } catch {
      // A locked-down webview still connects for this page load.
    }
  }
  known.set(active.machineId, active);
  announce(active);
  announceDescriptor(active);
}

// ---------------------------------------------------------------------------
// Every computer this device connects to (ADR-115)
//
// The machine in use is one record; the others the app keeps connected beside
// it each have a descriptor here, written from Connect's machine list. A
// transport is built for one machine and reads its descriptor by id on every
// dial, so bringing another computer to the front never sends one machine's
// relay mint or addresses to another's socket.
// ---------------------------------------------------------------------------

const known = new Map<string, ActiveRemote>();
const descriptorListeners = new Set<(descriptor: ActiveRemote) => void>();

function announceDescriptor(descriptor: ActiveRemote): void {
  for (const listener of [...descriptorListeners]) listener(descriptor);
}

/** Saves what this page load knows about dialing `descriptor.machineId`. */
export function rememberRemote(descriptor: ActiveRemote): void {
  const previous = known.get(descriptor.machineId);
  if (previous && JSON.stringify(previous) === JSON.stringify(descriptor)) return;
  known.set(descriptor.machineId, descriptor);
  announceDescriptor(descriptor);
}

/**
 * How to dial `machineId`: the machine in use when it is that one, else the
 * last descriptor remembered for it, else null.
 */
export function remoteDescriptor(machineId: string): ActiveRemote | null {
  const active = readActiveRemote();
  if (active?.machineId === machineId) return active;
  return known.get(machineId) ?? null;
}

/** Hears every change to one machine's descriptor. Returns the unsubscribe. */
export function onRemoteDescriptorChange(
  machineId: string,
  listener: (descriptor: ActiveRemote) => void,
): () => void {
  const wrapped = (descriptor: ActiveRemote) => {
    if (descriptor.machineId === machineId) listener(descriptor);
  };
  descriptorListeners.add(wrapped);
  return () => descriptorListeners.delete(wrapped);
}

/** Stop using an account machine's saved address and key after removal. */
export function forgetRemoteDescriptor(machineId: string): void {
  known.delete(machineId);
  if (readActiveRemote()?.machineId === machineId) clearActiveRemote();
}

/** Forgets every remembered descriptor (sign-out, tests). */
export function forgetRemoteDescriptors(): void {
  known.clear();
}

export function clearActiveRemote(): void {
  staleActive = null;
  try {
    if (!signedOutElsewhere()) storage()?.removeItem(ACTIVE_KEY);
  } catch {
    // Ignore.
  }
  announce(null);
}

/** Candidate transport paths for a machine, relay last as the fallback. */
export function pathsFor(active: ActiveRemote): PathConfig[] {
  const paths: PathConfig[] = [];
  const seen = new Set<string>();
  const relay = active.relay || active.addresses.some((address) => address.startsWith("relay:"));
  for (const address of active.addresses) {
    // `relay:<connect base>` is a marker, not a dialable endpoint: the
    // authenticated URL is minted per socket.
    if (!address.trim() || address.startsWith("relay:")) continue;
    let endpoint: string;
    try {
      endpoint = normalizeSecureUrl(address);
    } catch {
      continue;
    }
    if (seen.has(endpoint)) continue;
    seen.add(endpoint);
    paths.push({ kind: kindForEndpoint(endpoint), endpoint });
  }
  if (relay) {
    // The endpoint is a label. A path can join an existing relay socket.
    paths.push({ kind: "relay", endpoint: "relay" });
  }
  return paths;
}
