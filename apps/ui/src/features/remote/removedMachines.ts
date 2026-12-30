/**
 * Computers removed on this device (ADR-115).
 *
 * The app connects to every enabled computer on the account by itself. A
 * person who does not want one here (a shared box, a machine they only reach
 * from their laptop) removes it on this device: it stays on the account and
 * on every other device, and Settings → Hosts offers to add it back. Switching
 * a host off (ADR-057) is the account-wide answer; this is only this device's.
 *
 * The list is kept in this device's storage and forgotten at sign-out.
 */
import { useSyncExternalStore } from "react";
import { sharedKey, textsIn } from "@/lib/sharedKey";
import { signedOutElsewhere } from "@/lib/store/cache/instance";

const KEY = "rein.machines.removed";

const shared = sharedKey<ReadonlySet<string>>({
  key: KEY,
  parse: (stored) => new Set(textsIn(stored)),
  format: (ids) => (ids.size === 0 ? null : JSON.stringify([...ids])),
});

let removed = shared.read();
const listeners = new Set<() => void>();

/**
 * A locked-down webview keeps the answer for this page load. So does a tab whose
 * account another one signed out: the stored list is the next account's (ADR-321).
 */
function change(next: (latest: ReadonlySet<string>) => ReadonlySet<string>): void {
  if (signedOutElsewhere()) {
    removed = next(removed);
  } else {
    shared.change(next);
    removed = shared.read();
  }
  for (const listener of [...listeners]) listener();
}

/** The machine ids removed on this device. */
export function removedMachines(): ReadonlySet<string> {
  return removed;
}

export function isRemovedHere(machineId: string): boolean {
  return removed.has(machineId);
}

/** Stops connecting to `machineId` on this device. */
export function removeMachineHere(machineId: string): void {
  if (removed.has(machineId)) return;
  change((latest) => new Set([...latest, machineId]));
}

/** Connects to `machineId` again on this device. */
export function addMachineBack(machineId: string): void {
  if (!removed.has(machineId)) return;
  change((latest) => new Set([...latest].filter((id) => id !== machineId)));
}

/** Forgets every removal (sign-out), one another tab stored included. */
export function clearRemovedMachines(): void {
  // Also what another window removed, or this one could not read.
  try {
    if (!signedOutElsewhere()) window.localStorage.removeItem(KEY);
  } catch {
    // This page forgets them all the same.
  }
  if (removed.size > 0) change(() => new Set());
}

export function onRemovedMachinesChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useRemovedMachines(): ReadonlySet<string> {
  return useSyncExternalStore(onRemovedMachinesChange, removedMachines, removedMachines);
}

// Another window removed one, or added one back: this one lets go of it, too.
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", ({ key }) => {
    if ((key !== KEY && key !== null) || signedOutElsewhere()) return;
    removed = shared.read();
    for (const listener of [...listeners]) listener();
  });
}

/** Takes the stored list for this tab's: somebody signs in here (`joinStoredAccount`). */
export function rereadRemovedMachines(): void {
  shared.reset();
  removed = shared.read();
}
