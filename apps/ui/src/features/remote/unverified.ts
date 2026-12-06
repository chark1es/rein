/**
 * Computers this device claimed a pairing with whose code was not compared.
 *
 * Claiming a pairing (a QR, a typed code, a link) links this device to the
 * computer on the relay at once, before anyone compared the code; the relay's
 * linked list is therefore no proof the code check finished. This record is
 * that fact, kept beside the computer in use (`active.ts`) and like it free of
 * secrets: the computer's id and what the code check needs to open again (the
 * daemon key the claim pinned, the code derived from it, and which device and
 * relay claimed it).
 *
 * It outlives the screen: "Not now", Back, a reload and a restart all keep it.
 * Only "They match" (the code was compared), a mismatch that revoked this
 * device, or the device being revoked clears it. While a computer is in it,
 * picking that computer reopens the code check, or says the code has to be
 * compared first, and never saves or dials it (`pickMachine`).
 */

import type { ActiveRemote } from "./active";

const UNVERIFIED_KEY = "rein.remote.unverified";

export type UnverifiedClaim = {
  /** The computer as the claim described it, with the daemon key it pinned. */
  active: ActiveRemote;
  /** Which kind of claim pinned the key. */
  method: "qr" | "code";
  /** The code derived from that key, or null when it was never derived. */
  sas: string | null;
  /** The device that claimed; the code is only valid for its key. */
  deviceId: string | null;
  /** This claim, so a failed request removes only the record it wrote. */
  claimId: string;
  /** "Not now": Add a computer stops offering it, but the computer stays blocked. */
  setAside: boolean;
};

export type UnverifiedClaims = Readonly<Record<string, UnverifiedClaim>>;

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function isClaim(value: unknown): value is UnverifiedClaim {
  if (!value || typeof value !== "object") return false;
  const claim = value as Partial<UnverifiedClaim>;
  const active = claim.active as Partial<ActiveRemote> | undefined;
  return (
    !!active &&
    typeof active.machineId === "string" &&
    typeof active.connectUrl === "string" &&
    typeof active.daemonNoiseKey === "string" &&
    typeof claim.claimId === "string"
  );
}

/**
 * Normalises one stored claim. A record that lost part of what reopening its
 * code check needs still blocks its computer: only `sas` goes, so the pick
 * explains instead of reopening.
 */
function normalise(claim: UnverifiedClaim): UnverifiedClaim {
  const active = claim.active;
  return {
    active: {
      connectUrl: active.connectUrl,
      machineId: active.machineId,
      machineName: active.machineName ?? active.machineId,
      daemonNoiseKey: active.daemonNoiseKey,
      addresses: Array.isArray(active.addresses) ? active.addresses : [],
      online: active.online ?? true,
      relay: active.relay ?? true,
    },
    method: claim.method === "qr" ? "qr" : "code",
    sas: typeof claim.sas === "string" ? claim.sas : null,
    deviceId: typeof claim.deviceId === "string" ? claim.deviceId : null,
    claimId: claim.claimId,
    setAside: claim.setAside === true,
  };
}

export function readUnverifiedClaims(): UnverifiedClaims {
  const raw = storage()?.getItem(UNVERIFIED_KEY);
  if (!raw) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {};
  }
  if (!parsed || typeof parsed !== "object") return {};
  const claims: Record<string, UnverifiedClaim> = {};
  for (const value of Object.values(parsed as Record<string, unknown>)) {
    if (isClaim(value)) claims[value.active.machineId] = normalise(value);
  }
  return claims;
}

type Listener = (claims: UnverifiedClaims) => void;

const listeners = new Set<Listener>();

/**
 * Calls `listener` with every claim after each change. The value is the one
 * written, not read back, so a webview that refuses storage still keeps the
 * computer blocked for this page load. Returns the unsubscribe.
 */
export function onUnverifiedChange(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** What this page load holds; storage can refuse a write, this cannot. */
let current: UnverifiedClaims | null = null;

/** Every unverified claim this page load knows of. */
export function unverifiedClaims(): UnverifiedClaims {
  current ??= readUnverifiedClaims();
  return current;
}

function write(next: UnverifiedClaims): void {
  current = next;
  try {
    const store = storage();
    if (Object.keys(next).length === 0) store?.removeItem(UNVERIFIED_KEY);
    else store?.setItem(UNVERIFIED_KEY, JSON.stringify(next));
  } catch {
    // A locked-down webview still blocks the computer for this page load.
  }
  for (const listener of [...listeners]) listener(next);
}

/** Records a claim with its computer, replacing an older one with the same computer. */
export function recordUnverifiedClaim(claim: UnverifiedClaim): void {
  write({ ...unverifiedClaims(), [claim.active.machineId]: claim });
}

/** Updates the claim `claimId` names, if it is still the one recorded. */
export function updateUnverifiedClaim(
  claimId: string,
  update: (claim: UnverifiedClaim) => UnverifiedClaim,
): void {
  const found = Object.values(unverifiedClaims()).find((claim) => claim.claimId === claimId);
  if (!found) return;
  write({ ...unverifiedClaims(), [found.active.machineId]: update(found) });
}

/** Removes the claim `claimId` names, if it is still the one recorded. */
export function removeUnverifiedClaim(claimId: string): void {
  const found = Object.values(unverifiedClaims()).find((claim) => claim.claimId === claimId);
  if (!found) return;
  const { [found.active.machineId]: _removed, ...rest } = unverifiedClaims();
  write(rest);
}

/**
 * The code with this computer was compared ("They match") for this daemon
 * key. A newer claim with another key stays: its code was not compared.
 */
export function clearVerifiedClaim(machineId: string, daemonNoiseKey: string): void {
  const found = unverifiedClaims()[machineId];
  if (!found || found.active.daemonNoiseKey !== daemonNoiseKey) return;
  const { [machineId]: _removed, ...rest } = unverifiedClaims();
  write(rest);
}

/** This device was revoked: connect dropped every link it held. */
export function clearUnverifiedClaims(): void {
  if (Object.keys(unverifiedClaims()).length === 0) return;
  write({});
}

/** Marks a claim set aside ("Not now"), or offered again. */
export function setClaimAside(machineId: string, setAside: boolean): void {
  const found = unverifiedClaims()[machineId];
  if (!found || found.setAside === setAside) return;
  write({ ...unverifiedClaims(), [machineId]: { ...found, setAside } });
}

/** Forgets what this page load holds, so the next read is from storage (tests). */
export function reloadUnverifiedClaims(): UnverifiedClaims {
  current = readUnverifiedClaims();
  return current;
}

let claimCount = 0;

/** A new claim id, unique within and across page loads. */
export function newClaimId(): string {
  claimCount += 1;
  return `${Date.now().toString(36)}-${claimCount}-${Math.random().toString(36).slice(2, 8)}`;
}
