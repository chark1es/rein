/**
 * Which of the account's computers this device keeps a resume ticket for.
 *
 * The secret store cannot list what it holds (a keychain is read key by key),
 * and no list of computers names them all: one switched off for the account is
 * in none before the account is read. Signing out forgets exactly these. A
 * computer added over SSH is not the account's and is not here (ADR-142).
 */
import { signedOutElsewhere } from "@/lib/store/cache/instance";

const KEY = "rein.remote.tickets";
/** What this page named; a sign-out in another tab empties only the stored list. */
const named = new Set<string>();

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function read(): string[] {
  try {
    const parsed: unknown = JSON.parse(storage()?.getItem(KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((id) => typeof id === "string") : [];
  } catch {
    return [];
  }
}

/**
 * Names the computer a ticket is about to be kept for. False when another tab
 * signed this device out since: that ticket must not be kept.
 */
export function keepTicketFor(machineId: string): boolean {
  if (signedOutElsewhere()) return false;
  named.add(machineId);
  const stored = read();
  if (stored.includes(machineId)) return true;
  try {
    storage()?.setItem(KEY, JSON.stringify([...stored, machineId]));
  } catch {
    // This page still knows it.
  }
  return true;
}

export function ticketMachineIds(): string[] {
  return [...new Set([...read(), ...named])];
}

/** Their tickets are forgotten. The stored list is the next account's once another tab signed out. */
export function clearTicketMachines(): void {
  named.clear();
  try {
    if (!signedOutElsewhere()) storage()?.removeItem(KEY);
  } catch {
    // Nothing was stored either.
  }
}
