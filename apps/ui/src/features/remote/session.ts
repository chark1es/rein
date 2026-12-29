/**
 * The process-wide connect session.
 *
 * The transport factory is synchronous, but reading keychain credentials is
 * async. This module bridges the two: it lazily loads the saved credentials
 * and caches the resulting `ConnectClient` so token refreshes and the relay URL
 * mint see the same session.
 */

import { RelaySocketPool } from "@/lib/client/relaySockets";

import { ConnectClient, readCredentials } from "./connect";

let cached: ConnectClient | null = null;
let loading: Promise<ConnectClient | null> | null = null;
// Bumped whenever the session is replaced or ended, so a load that started
// before cannot install its client afterwards.
let generation = 0;
// Relay sockets are signed in as this session, so they end with it (ADR-292).
let sockets = new RelaySocketPool();

/** The relay sockets every computer of this session shares. */
export function relaySockets(): RelaySocketPool {
  return sockets;
}

function replaceRelaySockets(): void {
  sockets.retire();
  sockets = new RelaySocketPool();
}

/** Loads the signed-in client, if this device has credentials. */
export function loadConnectClient(): Promise<ConnectClient | null> {
  if (cached) return Promise.resolve(cached);
  const started = generation;
  loading ??= (async () => {
    const credentials = await readCredentials();
    if (!credentials || started !== generation) return null;
    cached = new ConnectClient(credentials);
    return cached;
  })().catch((error: unknown) => {
    // The secret store could not answer (ADR-100). That is not "signed
    // out", and the next call asks it again rather than keeping the failure.
    if (started === generation) loading = null;
    throw error;
  });
  return loading;
}

/** Returns the already-loaded client without touching storage. */
export function currentConnectClient(): ConnectClient | null {
  return cached;
}

export function setConnectClient(client: ConnectClient | null): void {
  if (cached && cached !== client) cached.close?.();
  if (cached !== client) replaceRelaySockets();
  generation += 1;
  cached = client;
  loading = client ? Promise.resolve(client) : null;
}

/** Mints a relay URL for the active machine, or `null` when signed out. */
export async function mintRelayUrlFor(machineId: string): Promise<string | null> {
  const client = await loadConnectClient();
  if (!client) return null;
  return client.mintRelayUrl(machineId);
}

export function resetConnectSession(): void {
  // A request or refresh still running on the old client must not write its
  // credentials back after sign-out.
  cached?.close?.();
  replaceRelaySockets();
  generation += 1;
  cached = null;
  loading = null;
}
