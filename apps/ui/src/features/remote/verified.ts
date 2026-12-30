/**
 * The computers whose code this device compared: an allowlist.
 *
 * Claiming a pairing (a QR, a typed code, a link) links this device to the
 * computer on the relay at once, before anyone compared the code, so the
 * relay's linked list is no proof the code check finished. This record is
 * that proof, kept beside the computer in use (`active.ts`) and like it free
 * of secrets: for one device identity (its rein-connect device id), each
 * computer's id and the daemon key whose code was compared.
 *
 * A pick (`pickMachine`) saves or dials a rein-connect computer only when it
 * is here with the daemon key rein-connect publishes now. Anything else (a
 * claim on its way, an answer lost on the way back, "Not now", a retry) is
 * simply absent, so it is blocked without anything having to be written.
 *
 * - "They match" adds the computer, for the key its code was derived from.
 * - The first time a device runs this, the set is seeded once from the
 *   computers it is already linked to (links made by older versions), and
 *   marked as begun; it is never seeded again (`seedVerified`).
 * - This device being revoked empties it, still begun.
 * - The demo (ADR-069) never writes it.
 * - A tab left open across another tab's sign-out changes only its own copy:
 *   the stored set is the next account's by then (ADR-321).
 */

import { signedOutElsewhere } from "@/lib/store/cache/instance";

const VERIFIED_KEY = "rein.remote.verified";

export type VerifiedMachines = {
  /** The rein-connect device the codes were compared on; null once emptied. */
  deviceId: string | null;
  /** Machine id to the daemon key (hex) whose code was compared. */
  machines: Readonly<Record<string, string>>;
};

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function read(): VerifiedMachines | null {
  let raw: string | null;
  try {
    raw = storage()?.getItem(VERIFIED_KEY) ?? null;
  } catch {
    return null;
  }
  if (raw === null) return null;
  // A record that does not parse was still begun: it stays empty, never
  // seeded again, so a damaged value can only block, not allow.
  const empty: VerifiedMachines = { deviceId: null, machines: {} };
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return empty;
  }
  if (!parsed || typeof parsed !== "object") return empty;
  const value = parsed as Partial<VerifiedMachines>;
  const machines: Record<string, string> = {};
  if (value.machines && typeof value.machines === "object") {
    for (const [id, key] of Object.entries(value.machines)) {
      if (typeof key === "string" && key) machines[id] = key;
    }
  }
  return { deviceId: typeof value.deviceId === "string" ? value.deviceId : null, machines };
}

/**
 * What this page load holds: `undefined` until read, null while the set was
 * never begun on this device. Storage can refuse a write; this cannot.
 */
let current: VerifiedMachines | null | undefined;

type Listener = (verified: VerifiedMachines | null) => void;

const listeners = new Set<Listener>();

/** Calls `listener` with the set after every change. Returns the unsubscribe. */
export function onVerifiedChange(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The set, or null when it was never begun on this device. */
export function verifiedMachines(): VerifiedMachines | null {
  if (current === undefined) current = read();
  return current;
}

/**
 * The set as storage holds it now, falling back to this page load's copy
 * when storage holds nothing (a webview that refuses writes). Another tab of
 * the same origin may have begun or changed the set since this one read it,
 * so every write starts from here, never from a cached copy alone.
 */
function fresh(): VerifiedMachines | null {
  const stored = read();
  if (stored !== null) current = stored;
  return current ?? null;
}

// Another tab's write: follow it, so this tab neither seeds over a set that
// was already begun nor allows a computer from a stale copy.
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key !== VERIFIED_KEY && event.key !== null) return;
    current = read();
    for (const listener of [...listeners]) listener(current);
  });
}

function write(next: VerifiedMachines): void {
  current = next;
  try {
    if (!signedOutElsewhere()) storage()?.setItem(VERIFIED_KEY, JSON.stringify(next));
  } catch {
    // A locked-down webview keeps the set for this page load.
  }
  for (const listener of [...listeners]) listener(next);
}

/** Whether `machineId` is allowed for `deviceId`, with exactly this daemon key. */
export function isVerified(
  verified: VerifiedMachines | null,
  deviceId: string | null | undefined,
  machineId: string,
  daemonNoiseKey: string,
): boolean {
  if (!verified || !deviceId || verified.deviceId !== deviceId) return false;
  return verified.machines[machineId] === daemonNoiseKey;
}

/**
 * The code with `machineId` was compared on `deviceId` for this daemon key.
 * A set kept for another device identity is replaced: its codes were derived
 * from that device's key, not this one's.
 */
export function addVerified(deviceId: string, machineId: string, daemonNoiseKey: string): void {
  const now = fresh();
  const machines = now?.deviceId === deviceId ? now.machines : {};
  write({ deviceId, machines: { ...machines, [machineId]: daemonNoiseKey } });
}

/**
 * Begins the set with the computers this device was already linked to, once:
 * a set already begun is left alone. Callers make sure no claim was sent
 * since the linked list they pass was asked for (`ensureVerifiedBegun`).
 * Storage is read again first: another tab may have begun the set (and then
 * claimed a computer) after this tab last looked.
 */
export function seedVerified(deviceId: string, machines: Record<string, string>): void {
  if (fresh() !== null) return;
  write({ deviceId, machines });
}

/** Drop the code comparison for a computer that left the account. */
export function forgetVerifiedMachine(machineId: string): void {
  const current = fresh();
  if (!current?.machines[machineId]) return;
  const { [machineId]: _removed, ...machines } = current.machines;
  write({ ...current, machines });
}

/** This device was revoked: connect dropped every link it held. Still begun. */
export function clearVerified(): void {
  write({ deviceId: null, machines: {} });
}

/** Forgets what this page load holds, so the next read is from storage (tests). */
export function reloadVerified(): VerifiedMachines | null {
  current = read();
  return current;
}

/** As on a device that never ran this: nothing stored, nothing begun (tests). */
export function forgetVerifiedForTests(): void {
  try {
    storage()?.removeItem(VERIFIED_KEY);
  } catch {
    // Ignore.
  }
  current = null;
  for (const listener of [...listeners]) listener(null);
}
