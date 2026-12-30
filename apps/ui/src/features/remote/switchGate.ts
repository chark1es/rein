/**
 * Whether this device may dial a machine, by its account-wide switch
 * (ADR-057).
 *
 * The app reconnects to the machine it last used as soon as it starts, before
 * the remote store has read Connect's machine list. It dials on the last
 * answer this device saw ({@link machineAdmittedNow}) without waiting, and
 * hears Connect's own answer beside the dial ({@link machineAdmitted}): a
 * machine switched off on another device while this one was closed is left
 * as soon as the first machine read says so (ADR-113), the same clean
 * disconnect as a switch seen while connected (ADR-057).
 *
 * When Connect cannot be reached, the last answer this device saw stands: the
 * machines it last knew to be off stay off, and any other machine may be
 * dialed, since a direct path is meant to work while Connect is down.
 *
 * This module holds no store, so the transport factory can use it without
 * importing the remote store.
 */
import type { MachineSummary } from "@/gen";
import { machineEnabled } from "@/lib/host-switch";
import { signedOutElsewhere } from "@/lib/store/cache/instance";

const OFF_KEY = "rein.remote.switched-off";

/** How long a dial waits for the first machine read before using the cache. */
export const FIRST_READ_WAIT_MS = 6_000;

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function readCache(): Set<string> {
  try {
    const raw = storage()?.getItem(OFF_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    return new Set(
      Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === "string") : [],
    );
  } catch {
    return new Set();
  }
}

function writeCache(off: ReadonlySet<string>): void {
  // Another tab signed this device out: the stored answer is the next account's.
  if (signedOutElsewhere()) return;
  try {
    if (off.size === 0) storage()?.removeItem(OFF_KEY);
    else storage()?.setItem(OFF_KEY, JSON.stringify([...off]));
  } catch {
    // A locked-down webview keeps the answer for this page load only.
  }
}

let off = readCache();
let settled = false;
let settle: () => void = () => undefined;
let firstRead = new Promise<void>((resolve) => {
  settle = resolve;
});

/** Machines whose main host Connect confirmed off, from a full machine read. */
export function noteMachines(machines: readonly MachineSummary[]): void {
  off = new Set(machines.filter((machine) => !machineEnabled(machine)).map(({ id }) => id));
  writeCache(off);
  noteReadSettled();
}

/** One machine's main host, as Connect saved it after a switch. */
export function noteMachineSwitch(machineId: string, enabled: boolean): void {
  const next = new Set(off);
  if (enabled) next.delete(machineId);
  else next.add(machineId);
  off = next;
  writeCache(off);
}

/**
 * The first machine read finished, or there is none to wait for (signed out,
 * Connect unreachable). Dials go ahead on what is known.
 */
export function noteReadSettled(): void {
  settled = true;
  settle();
}

/** Whether this device may dial `machineId` by the last answer it saw, now. */
export function machineAdmittedNow(machineId: string): boolean {
  return !off.has(machineId);
}

/** Whether this device may dial `machineId`, once the first read is in. */
export async function machineAdmitted(
  machineId: string,
  waitMs = FIRST_READ_WAIT_MS,
): Promise<boolean> {
  if (!settled) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      firstRead,
      new Promise<void>((resolve) => {
        timer = setTimeout(resolve, waitMs);
      }),
    ]);
    clearTimeout(timer);
  }
  return !off.has(machineId);
}

const refusedListeners = new Set<(machineId: string) => void>();

/** Hears about a dial refused here, so the remote store can leave that machine. */
export function onMachineRefused(listener: (machineId: string) => void): () => void {
  refusedListeners.add(listener);
  return () => refusedListeners.delete(listener);
}

/** The transport refused to dial `machineId`. */
export function noteMachineRefused(machineId: string): void {
  for (const listener of refusedListeners) listener(machineId);
}

/** Forgets what this account had switched off (sign-out). */
export function resetSwitchGate(): void {
  off = new Set();
  writeCache(off);
}

/** Test hook: back to a fresh start, re-reading the cache. */
export function restartSwitchGateForTests(): void {
  off = readCache();
  settled = false;
  firstRead = new Promise<void>((resolve) => {
    settle = resolve;
  });
}
