/**
 * New-device alerts and approvals in the app (ADR-117).
 *
 * Every app of an account learns, from `/v1/me`, which devices signed in
 * since it last looked and which are waiting for approval. The phone's push
 * alert says the same thing while the app is closed.
 */
import type { ConnectDevice, DeviceApproval } from "@/gen";

const SEEN_PREFIX = "rein.devices.seenAt.";

/** When this app last acknowledged the account's devices; null the first time. */
export function devicesSeenAt(userId: string): number | null {
  try {
    const raw = window.localStorage.getItem(`${SEEN_PREFIX}${userId}`);
    const value = raw === null ? Number.NaN : Number(raw);
    return Number.isFinite(value) ? value : null;
  } catch {
    return null;
  }
}

export function markDevicesSeen(userId: string, at: number): void {
  try {
    window.localStorage.setItem(`${SEEN_PREFIX}${userId}`, String(at));
  } catch {
    // Storage blocked: the notice shows again next time, which is safe.
  }
}

/**
 * Devices that signed in after `seenAt`, other than this one, still on the
 * account and not waiting (a waiting device has its own row).
 */
export function newDevices(
  devices: readonly ConnectDevice[],
  waiting: readonly DeviceApproval[],
  selfId: string | null,
  seenAt: number | null,
): ConnectDevice[] {
  if (seenAt === null) return [];
  const waitingIds = new Set(waiting.map((entry) => entry.device_id));
  return devices.filter((device) => {
    if (device.id === selfId || device.revoked_at || waitingIds.has(device.id)) return false;
    const created = Date.parse(device.created_at);
    return Number.isFinite(created) && created > seenAt;
  });
}

/** The account's other devices waiting for approval, soonest to lapse first. */
export function othersWaiting(
  waiting: readonly DeviceApproval[],
  selfId: string | null,
  now: number,
): DeviceApproval[] {
  return waiting
    .filter((entry) => entry.device_id !== selfId && Date.parse(entry.expires_at) > now)
    .sort((a, b) => Date.parse(a.expires_at) - Date.parse(b.expires_at));
}

/** This device's own wait, if it is waiting. */
export function ownWait(
  waiting: readonly DeviceApproval[],
  selfId: string | null,
): DeviceApproval | null {
  return waiting.find((entry) => entry.device_id === selfId) ?? null;
}

/** "m:ss" left before `expires_at`, never below zero. */
export function timeLeft(expiresAt: string, now: number): string {
  const left = Math.max(0, Math.round((Date.parse(expiresAt) - now) / 1000));
  return `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
}
