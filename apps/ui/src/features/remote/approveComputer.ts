/**
 * Approving a headless computer from any app of the account (ADR-117).
 *
 * `reind up` prints a code and a link to `<relay>/app/approve?code=…`. A
 * signed-in phone, browser or desktop looks the code up, shows which computer
 * is waiting, and approves it: the computer joins the account and every
 * device signed in to it can reach it (ADR-097).
 */
import type { DeviceGrantLookupResponse } from "@/gen";
import type { ConnectClient, ConnectError } from "./connect";

export const APPROVE_PATH = "/approve";

/** The code a link carried, trimmed to what a code can hold. */
export function codeFromSearch(search: string): string {
  const raw = new URLSearchParams(search).get("code") ?? "";
  return cleanCode(raw);
}

/** Upper case, letters, digits and dashes only, at most 32 characters. */
export function cleanCode(raw: string): string {
  return raw
    .toUpperCase()
    .replace(/[^A-Z0-9-]/g, "")
    .slice(0, 32);
}

/** Why an approval or lookup failed, as a key of `pairing:approve.errors`. */
export type ApproveFailure =
  | "notFound"
  | "expired"
  | "alreadyApproved"
  | "otherAccount"
  | "notApp"
  | "rateLimited"
  | "other";

export function approveFailure(error: unknown): ApproveFailure {
  const code = (error as Partial<ConnectError> | null)?.code;
  switch (code) {
    case "grant_not_found":
    case "grant_code_mismatch":
      return "notFound";
    case "grant_expired":
    case "grant_denied":
      return "expired";
    case "grant_already_approved":
      return "alreadyApproved";
    case "device_key_claimed":
      return "otherAccount";
    case "app_required":
    case "desktop_required":
      return "notApp";
    case "rate_limited":
      return "rateLimited";
    default:
      return "other";
  }
}

/** Seconds left before the request lapses, never below zero. */
export function secondsLeft(grant: DeviceGrantLookupResponse, now: number): number {
  const ends = Date.parse(grant.expires_at);
  return Number.isFinite(ends) ? Math.max(0, Math.round((ends - now) / 1000)) : 0;
}

export async function lookUp(
  client: ConnectClient,
  code: string,
): Promise<DeviceGrantLookupResponse> {
  return client.lookupDeviceGrant(code);
}

/** Approves by the code; resolves the new computer's machine id. */
export async function approve(client: ConnectClient, code: string): Promise<string | null> {
  const approved = await client.approveDeviceGrantByCode(code);
  return approved.device.machine_id ?? null;
}
