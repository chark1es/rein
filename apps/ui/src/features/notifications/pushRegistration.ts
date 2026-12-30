/**
 * Phone registration state shared by the post-paint watcher and sign-out.
 * The native switch must go off before credentials disappear, even if the
 * watcher has not loaded yet.
 */
import { currentConnectClient } from "@/features/remote/session";
import { nativeSetPushEnabled } from "@/lib/platform/push";
import { signedOutElsewhere } from "@/lib/store/cache/instance";

export const ENABLED_KEY = "rein.push.deviceAlerts";
const DEREGISTER_PENDING_KEY = "rein.push.deregisterPending";
const LAST_REGISTRATION_KEY = "rein.push.lastRegistration";
const REMOVED_WHILE_DENIED_KEY = "rein.push.removedWhileDenied";

export let lastRegistered = false;

export function noteRegistered(registered: boolean): void {
  lastRegistered = registered;
}

export function devicePushEnabled(): boolean {
  try {
    return window.localStorage.getItem(ENABLED_KEY) === "1";
  } catch {
    return false;
  }
}

/**
 * A removal the relay has not confirmed yet.
 *
 * Turning the switch off while the phone is offline, or a relay error, must not
 * leave a row that keeps alerting. The marker survives a restart and is retried
 * whenever this app is signed in until Connect answers.
 */
export function deregistrationPending(): boolean {
  try {
    return window.localStorage.getItem(DEREGISTER_PENDING_KEY) === "1";
  } catch {
    return false;
  }
}

export function rememberDeregistrationPending(pending: boolean): void {
  try {
    if (pending) window.localStorage.setItem(DEREGISTER_PENDING_KEY, "1");
    else window.localStorage.removeItem(DEREGISTER_PENDING_KEY);
  } catch {
    // Without storage, the next signed-in call still retries once per session.
  }
}

/**
 * Connect confirmed this phone's removal while the OS denied notifications.
 *
 * Until then every automatic visit with the permission denied sends the
 * removal again: a phone registered by an older build has no stored record of
 * that registration, so "nothing known" must not read as "nothing on Connect"
 * (ADR-221). Cleared by the next accepted registration, and whenever this
 * device's registration state is reset (switch off, sign-out, account gone).
 */
export function removedWhileDenied(): boolean {
  try {
    return window.localStorage.getItem(REMOVED_WHILE_DENIED_KEY) === "1";
  } catch {
    return false;
  }
}

export function rememberRemovedWhileDenied(removed: boolean): void {
  try {
    if (removed) window.localStorage.setItem(REMOVED_WHILE_DENIED_KEY, "1");
    else window.localStorage.removeItem(REMOVED_WHILE_DENIED_KEY);
  } catch {
    // Without storage, each visit while denied sends one more removal.
  }
}

/**
 * The last registration Connect accepted, as a digest of everything it
 * carried (account, device, token, platform, app version, finished alerts,
 * whether the build clears notifications) and when. The push token itself is never stored here.
 */
type LastRegistration = { fingerprint: string; at: number };

export function readLastRegistration(): LastRegistration | null {
  try {
    const raw = window.localStorage.getItem(LAST_REGISTRATION_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) return null;
    const { fingerprint, at } = parsed as Record<string, unknown>;
    return typeof fingerprint === "string" && typeof at === "number" ? { fingerprint, at } : null;
  } catch {
    return null;
  }
}

export function rememberLastRegistration(record: LastRegistration | null): void {
  try {
    if (record) window.localStorage.setItem(LAST_REGISTRATION_KEY, JSON.stringify(record));
    else window.localStorage.removeItem(LAST_REGISTRATION_KEY);
  } catch {
    // Without storage every visit registers again, as before.
  }
}

/**
 * Stops alerts after the account was deleted (ADR-068).
 *
 * Connect deleted every push registration with the account, so there is
 * nothing to remove and nothing to retry: a pending removal would only reach
 * the next account signed in here. The native flag still goes off at once.
 */
export function forgetDeviceAlertsOfDeletedAccount(): void {
  lastRegistered = false;
  // Another window signed out before: this phone's alerts are the next account's.
  if (signedOutElsewhere()) return;
  void nativeSetPushEnabled(false);
  rememberLastRegistration(null);
  rememberDeregistrationPending(false);
  rememberRemovedWhileDenied(false);
}

/**
 * Best-effort deregistration before credentials are forgotten at sign-out.
 *
 * Also performed by `POST /v1/auth/logout`; this keeps the removal immediate
 * when the sign-out starts from this phone. The native flag goes off first and
 * unconditionally, because it is the one guarantee that survives a relay that
 * cannot be reached: the notification service stops showing data messages even
 * while the row is still on Connect. A removal that does not answer in time is
 * recorded and retried at the next signed-in launch.
 */
export function deregisterDeviceAlertsOnSignOut(): void {
  lastRegistered = false;
  // The window that signed out before did this, and what is set since is the next account's.
  if (signedOutElsewhere()) return;
  // The local switch is this device's preference for the next sign-in; the
  // native flag is "signed in and switched on", so it can never stay on here.
  void nativeSetPushEnabled(false);
  rememberLastRegistration(null);
  rememberRemovedWhileDenied(false);
  if (!devicePushEnabled()) return;
  rememberDeregistrationPending(true);
  const client = currentConnectClient();
  if (!client) return;
  void client
    .deregisterPushDevice(client.device.id)
    .then(() => rememberDeregistrationPending(false))
    .catch(() => undefined);
}
