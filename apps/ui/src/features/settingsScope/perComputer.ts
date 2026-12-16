/**
 * One store per computer (ADR-159), kept across changes of the computer in
 * front. A list a store holds was read from its own computer, so it is never
 * shown under another one; the "front" store is simply this map's entry for
 * the computer in front now, so Settings' section for a computer and the
 * app's own screens (Voice, the composer) read the same store for it.
 *
 * A store belongs to one client of its computer: the same client object
 * stays with a computer as it comes to the front and goes behind (ADR-115),
 * but a new connection (switched off and on, reconnected, paired again) is a
 * new client. Then the computer gets a new, empty store bound to it: nothing
 * the last one read or still has in flight is shown, and no action reaches
 * the stopped client.
 */

import type { ReinClient } from "@/lib/client/client";
import { clientFor, getClient, getState, useApp } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";

/** The computer in front now; this device's own way in before one is. */
export function frontComputerKey(): MachineKey {
  try {
    return getState().focus ?? LOCAL_MACHINE;
  } catch {
    // A test's partial store has no state: the one computer is this device's.
    return LOCAL_MACHINE;
  }
}

/** The computer in front, re-rendering when another comes to the front. */
export function useFrontComputerKey(): MachineKey {
  return useApp((state) => (state as { focus?: MachineKey | null }).focus ?? LOCAL_MACHINE);
}

/**
 * The client a computer's store reads through now: `clientFor` gives the
 * app's own client for the computer in front, and that computer's otherwise.
 * Only when it names none for the computer in front (a store that keeps no
 * computers, as some tests' do) is the app's own client asked.
 */
export function computerClient(key: MachineKey): ReinClient {
  let client: ReinClient | null = null;
  try {
    client = clientFor(key);
  } catch {
    client = null;
  }
  if (client === null && key === frontComputerKey()) client = getClient();
  return client as ReinClient;
}

/**
 * Stands for "the app's own client" where no client is named for the
 * computer in front (a store that keeps no computers, as some tests' do): one
 * identity, so its store is kept, and sends go to `getClient()` as they are.
 */
const FRONT_FALLBACK = Object.freeze({});

/** Which client a computer's store belongs to now, or `null` while it has none. */
function currentClient(key: MachineKey): object | null {
  try {
    const client = clientFor(key);
    if (client) return client;
  } catch {
    // A store without computers: the fallback below.
  }
  return key === frontComputerKey() ? FRONT_FALLBACK : null;
}

/** The client to send through for an identity from `currentClient`. */
function sendThrough(identity: object): ReinClient {
  return (identity === FRONT_FALLBACK ? getClient() : identity) as ReinClient;
}

/** Re-renders when a computer's client is replaced, so its new store is used. */
export function useComputerClient(key: MachineKey): object | null {
  return useApp(() => currentClient(key));
}

const clientIds = new WeakMap<object, number>();
let nextClientId = 1;

function clientId(client: object | null): number {
  if (client === null) return 0;
  let id = clientIds.get(client);
  if (id === undefined) {
    id = nextClientId++;
    clientIds.set(client, id);
  }
  return id;
}

/**
 * One string naming each computer's current client, re-rendering when any is
 * replaced: a page that holds several computers' stores keys on it.
 */
export function useComputerClients(keys: readonly MachineKey[]): string {
  return useApp(() =>
    keys.map((key) => `${key}\u0001${clientId(currentClient(key))}`).join("\u0000"),
  );
}

const storeGenerations = new WeakMap<object, number>();
let nextGeneration = 1;

/**
 * A number for one store: a computer's new store (a new client) has a new
 * one, so the part of a page built on the last store is built afresh and its
 * reads run through the new client.
 */
export function storeGeneration(store: object): number {
  let generation = storeGenerations.get(store);
  if (generation === undefined) {
    generation = nextGeneration++;
    storeGenerations.set(store, generation);
  }
  return generation;
}

const resetters = new Set<() => void>();

/** A map of one store per computer, made by `create` on first use. */
export function perComputer<S>(create: (key: MachineKey, clientOf: () => ReinClient) => S): {
  of: (key: MachineKey) => S;
  front: () => S;
  forget: () => void;
} {
  const stores = new Map<MachineKey, { client: object | null; store: S }>();
  function of(key: MachineKey): S {
    const client = currentClient(key);
    let entry = stores.get(key);
    // A computer with no client yet keeps what it has until one comes; a new
    // client gets a new store, bound to it alone.
    if (entry === undefined || (client !== null && entry.client !== client)) {
      const bound = client;
      // It sends only while its client is still the computer's: once that
      // one stops (and before a new one comes), it sends nothing.
      entry = {
        client: bound,
        store: create(
          key,
          () =>
            (bound !== null && currentClient(key) === bound
              ? sendThrough(bound)
              : null) as ReinClient,
        ),
      };
      stores.set(key, entry);
    }
    return entry.store;
  }
  const forget = () => stores.clear();
  resetters.add(forget);
  return { of, front: () => of(frontComputerKey()), forget };
}

/** Forgets every computer's stores, between tests. */
export function resetPerComputerStoresForTests(): void {
  for (const reset of resetters) reset();
}
