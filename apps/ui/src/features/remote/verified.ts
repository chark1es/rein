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

import { changeKey, readKey } from "@/lib/sharedKey";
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

function parse(raw: string | null): VerifiedMachines | null {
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
  // Not known is not "never begun": it is asked again the next time.
  if (current === undefined) current = read();
  return current ?? null;
}

/** The set in storage, or undefined where storage does not say. */
function read(): VerifiedMachines | null | undefined {
  const raw = readKey(VERIFIED_KEY);
  return raw === undefined ? undefined : parse(raw);
}

/**
 * The set as storage holds it now, falling back to this page load's copy
 * when storage holds nothing (a webview that refuses writes). Another tab of
 * the same origin may have begun or changed the set since this one read it,
 * so every write starts from here, never from a cached copy alone.
 */
function fresh(): VerifiedMachines | null {
  // The stored set is the next account's by then, and this tab's own is here alone.
  if (signedOutElsewhere()) return current ?? null;
  const stored = read();
  if (stored) current = stored;
  else if (stored === null) current ??= null;
  return current ?? null;
}

// Another tab's write: follow it, so this tab neither seeds over a set that
// was already begun nor allows a computer from a stale copy.
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if ((event.key !== VERIFIED_KEY && event.key !== null) || signedOutElsewhere()) return;
    const stored = read();
    if (stored === undefined) return;
    current = stored;
    for (const listener of [...listeners]) listener(current);
  });
}

/** Stores the set as `next` makes it. A locked-down webview keeps it for this page load. */
function change(next: (now: VerifiedMachines | null) => VerifiedMachines): void {
  const now = fresh();
  const made = next(now);
  current = made;
  if (!signedOutElsewhere()) {
    changeKey(VERIFIED_KEY, (stored) => JSON.stringify(next(parse(stored) ?? now)));
  }
  for (const listener of [...listeners]) listener(made);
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
  change((now) => {
    const machines = now?.deviceId === deviceId ? now.machines : {};
    return { deviceId, machines: { ...machines, [machineId]: daemonNoiseKey } };
  });
}

/**
 * Begins the set with the computers this device was already linked to, once:
 * a set already begun is left alone. Callers make sure no claim was sent
 * since the linked list they pass was asked for (`ensureVerifiedBegun`).
 * Storage is read again first: another tab may have begun the set (and then
 * claimed a computer) after this tab last looked.
 */
export function seedVerified(deviceId: string, machines: Record<string, string>): void {
  // Nor where storage does not say whether it was begun: the next read may.
  if (fresh() !== null || current === undefined) return;
  change(() => ({ deviceId, machines }));
}

/** Drop the code comparison for a computer that left the account. */
export function forgetVerifiedMachine(machineId: string): void {
  if (!fresh()?.machines[machineId]) return;
  change((now) => {
    const { [machineId]: _removed, ...machines } = now?.machines ?? {};
    return { deviceId: now?.deviceId ?? null, machines };
  });
}

/** This device was revoked: connect dropped every link it held. Still begun. */
export function clearVerified(): void {
  const empty: VerifiedMachines = { deviceId: null, machines: {} };
  // Whatever it holds, and also where storage does not say.
  try {
    if (!signedOutElsewhere()) storage()?.setItem(VERIFIED_KEY, JSON.stringify(empty));
  } catch {
    // This page load holds none all the same.
  }
  current = empty;
  for (const listener of [...listeners]) listener(empty);
}

/** Forgets what this page load holds, so the next read is from storage (tests). */
export function reloadVerified(): VerifiedMachines | null {
  current = read();
  return current ?? null;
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
