/**
 * The account's computers this device last kept connected (ADR-297), so every
 * one of them, with its saved threads, is there at the next launch before
 * rein-connect answers, and without a network at all.
 *
 * Only what `machineSync.ts` decided to keep from a complete account read is
 * written: a computer this device was allowed to reach, with the daemon key it
 * was allowed for. Nothing here is a credential. The record belongs to one
 * account, device and rein-connect; anything else reads as nothing. Each entry
 * is checked again as it is read: not removed here, not last seen switched off
 * (ADR-057), and either vouched for by the account (ADR-097) or still on this
 * device's list of compared codes with that same key. The first real read then
 * decides as it always did.
 *
 * It goes at sign-out, and a computer's entry with the computer. The record is
 * shared by every tab, so one left open across another's sign-out neither reads,
 * writes nor clears it: what is there by now is the next account's.
 */

import { signedOutElsewhere } from "@/lib/store/cache/instance";
import { type ActiveRemote, readActiveRemote } from "./active";
import { machineAdmittedNow } from "./switchGate";
import { isVerified, type VerifiedMachines } from "./verified";

const KEY = "rein.remote.computers";

/** Whose record it is. */
export type SavedMachinesOwner = { userId: string; deviceId: string; connectUrl: string };

export type SavedMachine = {
  descriptor: ActiveRemote;
  /** The account vouched for its key; otherwise its code was compared here. */
  accountTrusted: boolean;
};

type SavedRecord = SavedMachinesOwner & { machines: SavedMachine[] };

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function text(value: unknown): value is string {
  return typeof value === "string" && value !== "";
}

function parseMachine(value: unknown): SavedMachine | null {
  const entry = value as Partial<SavedMachine> | null;
  const descriptor = entry?.descriptor as Partial<ActiveRemote> | undefined;
  if (
    !descriptor ||
    !text(descriptor.machineId) ||
    !text(descriptor.daemonNoiseKey) ||
    !text(descriptor.connectUrl)
  ) {
    return null;
  }
  return {
    descriptor: {
      connectUrl: descriptor.connectUrl,
      machineId: descriptor.machineId,
      machineName: descriptor.machineName ?? descriptor.machineId,
      daemonNoiseKey: descriptor.daemonNoiseKey,
      addresses: Array.isArray(descriptor.addresses) ? descriptor.addresses.filter(text) : [],
      online: descriptor.online === true,
      relay: descriptor.relay !== false,
    },
    accountTrusted: entry?.accountTrusted === true,
  };
}

function read(): SavedRecord | null {
  try {
    const parsed = JSON.parse(storage()?.getItem(KEY) ?? "null") as Partial<SavedRecord> | null;
    if (
      !parsed ||
      !text(parsed.userId) ||
      !text(parsed.deviceId) ||
      !text(parsed.connectUrl) ||
      !Array.isArray(parsed.machines)
    ) {
      return null;
    }
    return {
      userId: parsed.userId,
      deviceId: parsed.deviceId,
      connectUrl: parsed.connectUrl,
      machines: parsed.machines.flatMap((entry) => parseMachine(entry) ?? []),
    };
  } catch {
    return null;
  }
}

/** Replaces the record with what the account read just decided. */
export function saveMachines(owner: SavedMachinesOwner, machines: SavedMachine[]): void {
  if (signedOutElsewhere()) return;
  if (machines.length === 0) {
    clearSavedMachines();
    return;
  }
  try {
    const next = JSON.stringify({ ...owner, machines } satisfies SavedRecord);
    if (storage()?.getItem(KEY) !== next) storage()?.setItem(KEY, next);
  } catch {
    // A locked-down webview waits for rein-connect, as before.
  }
}

/** The computers of the last account read this device may still reach. */
export function savedMachines(
  owner: SavedMachinesOwner,
  checks: { removed: ReadonlySet<string>; verified: VerifiedMachines | null },
): SavedMachine[] {
  if (signedOutElsewhere()) return [];
  const record = read();
  if (!record) return [];
  if (
    record.userId !== owner.userId ||
    record.deviceId !== owner.deviceId ||
    record.connectUrl !== owner.connectUrl
  ) {
    clearSavedMachines();
    return [];
  }
  const active = readActiveRemote();
  return record.machines.filter(({ descriptor, accountTrusted }) => {
    const { machineId, daemonNoiseKey } = descriptor;
    if (checks.removed.has(machineId) || !machineAdmittedNow(machineId)) return false;
    // The computer in use has its own record; one with another key is newer.
    if (active?.machineId === machineId && active.daemonNoiseKey !== daemonNoiseKey) return false;
    return accountTrusted || isVerified(checks.verified, owner.deviceId, machineId, daemonNoiseKey);
  });
}

/**
 * Every computer in the record, whoever it is for and whatever its trust: for
 * what must be cleaned up with it, never for dialing.
 */
export function savedMachineIds(): string[] {
  return read()?.machines.map(({ descriptor }) => descriptor.machineId) ?? [];
}

/** Drops one computer: it was removed here or from the account. */
export function forgetSavedMachine(machineId: string): void {
  const record = read();
  if (!record?.machines.some(({ descriptor }) => descriptor.machineId === machineId)) return;
  const { machines, ...owner } = record;
  saveMachines(
    owner,
    machines.filter(({ descriptor }) => descriptor.machineId !== machineId),
  );
}

/** Forgets all of them (sign-out, another account). */
export function clearSavedMachines(): void {
  if (signedOutElsewhere()) return;
  try {
    storage()?.removeItem(KEY);
  } catch {
    // Ignore.
  }
}
