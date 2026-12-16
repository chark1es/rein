/**
 * One store per computer (ADR-159), kept across changes of the computer in
 * front. A list a store holds was read from its own computer, so it is never
 * shown under another one; the "front" store is simply this map's entry for
 * the computer in front now, so Settings' section for a computer and the
 * app's own screens (Voice, the composer) read the same store for it.
 *
 * A store reads through the app's own client while its computer is in front
 * (the same client `clientFor` gives for it) and through that computer's own
 * client otherwise.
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

/** The client a computer's store reads through now. */
export function computerClient(key: MachineKey): ReinClient {
  return (key === frontComputerKey() ? getClient() : clientFor(key)) as ReinClient;
}

const resetters = new Set<() => void>();

/** A map of one store per computer, made by `create` on first use. */
export function perComputer<S>(create: (key: MachineKey, clientOf: () => ReinClient) => S): {
  of: (key: MachineKey) => S;
  front: () => S;
  forget: () => void;
} {
  const stores = new Map<MachineKey, S>();
  function of(key: MachineKey): S {
    let store = stores.get(key);
    if (store === undefined) {
      store = create(key, () => computerClient(key));
      stores.set(key, store);
    }
    return store;
  }
  const forget = () => stores.clear();
  resetters.add(forget);
  return { of, front: () => of(frontComputerKey()), forget };
}

/** Forgets every computer's stores, between tests. */
export function resetPerComputerStoresForTests(): void {
  for (const reset of resetters) reset();
}
