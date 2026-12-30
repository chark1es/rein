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
import { signedOutElsewhere } from "@/lib/store/cache/instance";

const KEY = "rein.machines.removed";

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function read(): ReadonlySet<string> {
  try {
    const raw = storage()?.getItem(KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    return new Set(
      Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === "string") : [],
    );
  } catch {
    return new Set();
  }
}

let removed = read();
const listeners = new Set<() => void>();

function write(next: ReadonlySet<string>): void {
  removed = next;
  try {
    // Another tab signed this device out: the stored list is the next account's.
    if (signedOutElsewhere()) return;
    if (next.size === 0) storage()?.removeItem(KEY);
    else storage()?.setItem(KEY, JSON.stringify([...next]));
  } catch {
    // A locked-down webview keeps the answer for this page load.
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
  write(new Set([...removed, machineId]));
}

/** Connects to `machineId` again on this device. */
export function addMachineBack(machineId: string): void {
  if (!removed.has(machineId)) return;
  const next = new Set(removed);
  next.delete(machineId);
  write(next);
}

/** Forgets every removal (sign-out), one another tab stored included. */
export function clearRemovedMachines(): void {
  if (removed.size > 0 || read().size > 0) write(new Set());
}

export function onRemovedMachinesChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useRemovedMachines(): ReadonlySet<string> {
  return useSyncExternalStore(onRemovedMachinesChange, removedMachines, removedMachines);
}

/** Takes the stored list for this tab's: somebody signs in here (`joinStoredAccount`). */
export function rereadRemovedMachines(): void {
  removed = read();
}
