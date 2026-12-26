/**
 * Phone alerts: registration with Connect and the foreground route
 * (ADR-051, ADR-052).
 *
 * The daemon publishes transitions; Connect decides and sends them; this module
 * only makes the phone reachable. The chosen state is this device's own, so it
 * lives in `localStorage`; the authoritative registration is the relay row it
 * creates. The shell asks APNs or FCM for a fresh token on every launch, and
 * this module re-registers with that token on launch and whenever the app
 * returns to the foreground, so a token either provider replaced reaches the
 * relay instead of a cached one staying there forever.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { remoteStore } from "@/features/remote/remoteStore";
import { currentConnectClient } from "@/features/remote/session";
import type { ThreadSummary } from "@/gen";
import { i18n, translateNamespace } from "@/lib/i18n";
import { isWorking } from "@/lib/inbox";
import {
  type DevicePushPermission,
  deviceAlertsPlatform,
  deviceAlertsShell,
  nativeCancelStoppedLiveThreads,
  nativePushStatus,
  nativePushToken,
  nativeRequestPushPermission,
  nativeSetLiveUpdates,
  nativeSetPushEnabled,
  setForegroundThread,
} from "@/lib/platform/push";
import { store } from "@/lib/store/appStore";

const ENABLED_KEY = "rein.push.deviceAlerts";
const LIVE_UPDATES_KEY = "rein.push.liveUpdates";
const FINISHED_MUTED_KEY = "rein.push.finishedMuted";
const DEREGISTER_PENDING_KEY = "rein.push.deregisterPending";
const LAST_REGISTRATION_KEY = "rein.push.lastRegistration";
const REMOVED_WHILE_DENIED_KEY = "rein.push.removedWhileDenied";
const PACKAGE_NAME = "dev.spwnd.rein";

/**
 * An unchanged registration is still sent again this often, so a row
 * Connect lost comes back within a day (ADR-221).
 */
export const REGISTRATION_REFRESH_MS = 24 * 60 * 60 * 1000;

export type DeviceAlertsState = {
  /** This is a phone shell, so the row belongs on Settings. */
  supported: boolean;
  /** The build can receive alerts; `null` when the shell did not answer. */
  available: boolean | null;
  permission: DevicePushPermission;
  /** This device's switch; only meaningful while signed in. */
  enabled: boolean;
  /** A successful registration is known to exist for this install. */
  registered: boolean;
  /** The signed-in relay has a sender for this phone's platform. */
  configured: boolean | null;
  /** The relay can mute finished turns; `null` when it did not answer. */
  canMuteFinished: boolean | null;
  /**
   * A muted finish removes the thread's notification: this build handles the
   * frame and the relay sends it. `null` when the relay did not answer.
   */
  clearsMuted: boolean | null;
  token: string | null;
  error: string | null;
};

let started = false;
let lastRegistered = false;

export function devicePushEnabled(): boolean {
  try {
    return window.localStorage.getItem(ENABLED_KEY) === "1";
  } catch {
    return false;
  }
}

/** Whether this phone wants an alert when a turn finishes; on by default. */
export function deviceFinishedAlertsEnabled(): boolean {
  try {
    return window.localStorage.getItem(FINISHED_MUTED_KEY) !== "1";
  } catch {
    return true;
  }
}

/**
 * Mutes or restores this phone's finished alerts (ADR-269).
 *
 * Connect filters them, so the choice only takes effect once a registration
 * carries it. One that fails keeps the choice and says why: the next launch or
 * return to the app sends it again, because the last accepted registration no
 * longer matches.
 */
export async function setDeviceFinishedAlerts(enabled: boolean): Promise<DeviceAlertsState> {
  try {
    if (enabled) window.localStorage.removeItem(FINISHED_MUTED_KEY);
    else window.localStorage.setItem(FINISHED_MUTED_KEY, "1");
  } catch {
    // Without storage the choice cannot be kept.
  }
  if (!devicePushEnabled()) return readDeviceAlerts();
  try {
    await registerDeviceAlerts();
  } catch (error) {
    return { ...(await readDeviceAlerts()), error: describe(error) };
  }
  return readDeviceAlerts();
}

/** Whether this phone can show an ongoing Live Update (Android only). */
export function deviceLiveUpdatesSupported(): boolean {
  return deviceAlertsPlatform() === "android";
}

/**
 * Whether the Live Updates switch does anything on this phone right now.
 *
 * A Live Update is one of this phone's own alerts, so it needs Device
 * notifications on and allowed; until then the switch is shown but inert.
 */
export function deviceLiveUpdatesUsable(device: DeviceAlertsState | null): boolean {
  return device?.enabled === true && device.permission === "granted";
}

/** The separate Live Updates switch; off by default. */
export function deviceLiveUpdatesEnabled(): boolean {
  try {
    return window.localStorage.getItem(LIVE_UPDATES_KEY) === "1";
  } catch {
    return false;
  }
}

/**
 * Saves the Live Updates switch and mirrors it to the notification service.
 *
 * The service runs without the WebView, so it reads the persisted flag before
 * showing a running turn; turning it off also cancels what is showing.
 */
export async function setDeviceLiveUpdates(enabled: boolean): Promise<void> {
  try {
    if (enabled) window.localStorage.setItem(LIVE_UPDATES_KEY, "1");
    else window.localStorage.removeItem(LIVE_UPDATES_KEY);
  } catch {
    // Without storage the setting applies to this session only.
  }
  await nativeSetLiveUpdates(enabled);
}

/**
 * The threads one machine's snapshot lists with no turn running, sorted.
 *
 * A Live Update for one of these is stale: the turn ended by a Stop, a grouped
 * finish that names no thread, or while the app was closed. A queued turn that
 * keeps the thread working is not listed. Neither is any thread this machine
 * does not know: it may be another machine's agent, still running, and its
 * `working` frame comes once per turn, so cancelling it would lose it for good.
 */
export function stoppedThreads(threads: Record<string, ThreadTurnState>): string[] {
  return Object.entries(threads)
    .filter(([, thread]) => !isWorking(thread))
    .map(([threadId]) => threadId)
    .sort();
}

type ThreadTurnState = Pick<ThreadSummary, "tab" | "section" | "working">;

/** Whether this install is signed in to Connect right now. */
function signedIn(): boolean {
  return remoteStore.getState().phase === "signed_in";
}

/**
 * Mirrors "signed in and switched on" to the phone's notification service.
 *
 * The service runs without the WebView, so it reads this persisted flag before
 * showing a data message. Signing out must drop it even when the switch is
 * still on: the row may outlive the credentials, and the old account's titles
 * must never reach the lock screen.
 */
function mirrorNativeFlag(): void {
  void nativeSetPushEnabled(devicePushEnabled() && signedIn());
}

function rememberEnabled(enabled: boolean): void {
  try {
    if (enabled) window.localStorage.setItem(ENABLED_KEY, "1");
    else window.localStorage.removeItem(ENABLED_KEY);
  } catch {
    // A locked-down webview still keeps the in-memory registration.
  }
  mirrorNativeFlag();
}

/**
 * A removal the relay has not confirmed yet.
 *
 * Turning the switch off while the phone is offline, or a relay error, must not
 * leave a row that keeps alerting. The marker survives a restart and is retried
 * whenever this app is signed in until Connect answers.
 */
function deregistrationPending(): boolean {
  try {
    return window.localStorage.getItem(DEREGISTER_PENDING_KEY) === "1";
  } catch {
    return false;
  }
}

function rememberDeregistrationPending(pending: boolean): void {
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
function removedWhileDenied(): boolean {
  try {
    return window.localStorage.getItem(REMOVED_WHILE_DENIED_KEY) === "1";
  } catch {
    return false;
  }
}

function rememberRemovedWhileDenied(removed: boolean): void {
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

function readLastRegistration(): LastRegistration | null {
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

function rememberLastRegistration(record: LastRegistration | null): void {
  try {
    if (record) window.localStorage.setItem(LAST_REGISTRATION_KEY, JSON.stringify(record));
    else window.localStorage.removeItem(LAST_REGISTRATION_KEY);
  } catch {
    // Without storage every visit registers again, as before.
  }
}

/** A SHA-256 digest of the registration's parts, or null without Web Crypto. */
async function registrationFingerprint(parts: readonly string[]): Promise<string | null> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) return null;
  try {
    const digest = await subtle.digest("SHA-256", new TextEncoder().encode(parts.join("\n")));
    return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join(
      "",
    );
  } catch {
    return null;
  }
}

function describe(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

/** Reads the true state from the shell and, when signed in, the relay. */
export async function readDeviceAlerts(): Promise<DeviceAlertsState> {
  const supported = deviceAlertsShell();
  if (!supported) {
    return {
      supported: false,
      available: false,
      permission: "unknown",
      enabled: devicePushEnabled(),
      registered: false,
      configured: null,
      canMuteFinished: null,
      clearsMuted: null,
      token: null,
      error: null,
    };
  }
  const result = await nativePushStatus();
  const status = result.kind === "checked" ? result.status : null;
  // A failed command says nothing about whether this build can push.
  const available =
    result.kind === "checked" ? result.status.available : result.kind === "failed" ? null : false;
  let error = result.kind === "failed" ? result.error : null;
  let configured: boolean | null = null;
  let canMuteFinished: boolean | null = null;
  let clearsMuted: boolean | null = null;
  let registered = lastRegistered;
  const client = currentConnectClient();
  if (client) {
    try {
      const relay = await client.pushStatus();
      // A relay with only one platform's sender configured must not tell the
      // other platform that alerts will arrive. Older relays have no per-
      // platform answer, so their account-wide flag is the best there is.
      configured = relay.platform_configured ?? relay.configured;
      // A relay from before ADR-269 does not send the field and mutes nothing.
      canMuteFinished = typeof relay.finished === "boolean";
      clearsMuted = relay.clears === true;
      // The relay answers about this device's own row. The account's other
      // phones say nothing about whether this one can receive an alert.
      registered = relay.registered === true;
      lastRegistered = registered;
    } catch (caught) {
      // Unknown, not "no sender": the next read can succeed.
      configured = null;
      error = describe(caught);
    }
  }
  return {
    supported,
    available,
    permission: status?.permission ?? "unknown",
    enabled: devicePushEnabled(),
    registered,
    configured,
    canMuteFinished,
    clearsMuted,
    token: status?.token ?? null,
    error,
  };
}

/**
 * Registers this install with Connect, rotating any old token.
 *
 * Only while the OS allows this app's notifications: FCM and APNs hand out
 * tokens without that permission, and a registered phone whose notifications
 * were turned off in the OS settings would keep being woken for alerts it
 * cannot show. Whatever Connect has for this phone is removed instead, once
 * per denial, whether or not this install remembers registering (ADR-221).
 *
 * With `onlyIfChanged` (the automatic launch, sign-in and foreground paths),
 * a registration identical to the last one Connect accepted is not sent
 * again until {@link REGISTRATION_REFRESH_MS} has passed: a new token, app
 * version, device, account or finished-alerts choice always is.
 */
export async function registerDeviceAlerts({
  onlyIfChanged = false,
}: {
  onlyIfChanged?: boolean;
} = {}): Promise<void> {
  if (isDemoMode()) throw new Error(i18n.t("shell:demo.unavailable"));
  const client = currentConnectClient();
  if (!client) throw new Error(await translateNamespace("settings", "notifications.device.signIn"));
  const result = await nativePushStatus();
  if (result.kind === "failed") throw new Error(result.error);
  if (result.kind !== "checked" || !result.status.available) {
    throw new Error(await translateNamespace("settings", "notifications.buildCannotReceive"));
  }
  if (result.status.permission === "denied") {
    // Turned off in the OS settings: the switch keeps the person's choice,
    // but Connect must stop waking this phone until the OS allows it again.
    // Not knowing of a registration proves nothing (an older build made it
    // and stored no record), so the removal is sent until Connect confirms
    // it once; a failed one stays pending and is retried on the next visit.
    if (devicePushEnabled() && !removedWhileDenied()) {
      rememberDeregistrationPending(true);
      await reconcileDeviceDeregistration();
      if (!deregistrationPending()) rememberRemovedWhileDenied(true);
    }
    rememberLastRegistration(null);
    return;
  }
  // Not asked yet, or a shell that cannot tell: nothing to register until
  // the OS allows it (the switch-on asks first).
  if (result.status.permission !== "granted") return;
  const token = await nativePushToken();
  const platform = deviceAlertsPlatform() ?? "android";
  const finished = deviceFinishedAlertsEnabled();
  const fingerprint = await registrationFingerprint([
    remoteStore.getState().user?.id ?? "",
    client.device.id,
    token,
    platform,
    result.status.appVersion,
    PACKAGE_NAME,
    finished ? "finished" : "finished-muted",
    result.status.clears ? "clears" : "",
  ]);
  const last = readLastRegistration();
  if (
    onlyIfChanged &&
    fingerprint !== null &&
    last?.fingerprint === fingerprint &&
    // A clock set back puts `at` in the future: that is no proof of a recent
    // send, so the registration goes out rather than wait for the clock.
    Date.now() >= last.at &&
    Date.now() - last.at < REGISTRATION_REFRESH_MS &&
    !deregistrationPending()
  ) {
    return;
  }
  await client.registerPushDevice({
    deviceId: client.device.id,
    token,
    platform,
    appVersion: result.status.appVersion,
    // Android's package name, or the iPhone's bundle id: the relay sends an
    // iPhone's alerts under its bundle id as the APNs topic, so one relay
    // serves this app and h4rn 1.x's (ADR-066).
    packageName: PACKAGE_NAME,
    finished,
    clears: result.status.clears,
  });
  // The switch, or the whole session, may have been turned off while the PUT
  // was in flight. A fresh registration must not revive a phone the person
  // already silenced: keep the removal marker and finish the removal instead.
  if (!devicePushEnabled() || !signedIn()) {
    rememberDeregistrationPending(true);
    await reconcileDeviceDeregistration();
    return;
  }
  // A fresh registration supersedes any removal that was still pending, and
  // the next denial must remove it again.
  rememberDeregistrationPending(false);
  rememberRemovedWhileDenied(false);
  lastRegistered = true;
  rememberLastRegistration(fingerprint === null ? null : { fingerprint, at: Date.now() });
}

/** Turns the switch on, asking for permission and registering. */
export async function enableDeviceAlerts(): Promise<DeviceAlertsState> {
  try {
    await nativeRequestPushPermission();
  } catch (caught) {
    // A refused dialog, or a shell that could not ask, still leaves the switch
    // where it was; tell the person why instead of freezing it.
    rememberEnabled(false);
    const state = await readDeviceAlerts();
    return { ...state, enabled: false, error: describe(caught) };
  }
  const result = await nativePushStatus();
  if (result.kind === "failed") {
    rememberEnabled(false);
    const state = await readDeviceAlerts();
    return { ...state, enabled: false, error: result.error };
  }
  if (result.kind !== "checked" || result.status.permission !== "granted") {
    return readDeviceAlerts();
  }
  rememberEnabled(true);
  try {
    await registerDeviceAlerts();
  } catch (error) {
    rememberEnabled(false);
    const state = await readDeviceAlerts();
    return { ...state, enabled: false, error: describe(error) };
  }
  return readDeviceAlerts();
}

/** Turns the switch off and removes the relay registration. */
export async function disableDeviceAlerts(): Promise<DeviceAlertsState> {
  rememberEnabled(false);
  rememberLastRegistration(null);
  rememberRemovedWhileDenied(false);
  const client = currentConnectClient();
  if (client) {
    // Mark the removal before trying it: a failed request must leave a note
    // that the next signed-in visit retries, not a phone that keeps alerting
    // while its switch reads Off.
    rememberDeregistrationPending(true);
    try {
      await client.deregisterPushDevice(client.device.id);
      rememberDeregistrationPending(false);
    } catch {
      // Connect did not confirm; `reconcileDeviceDeregistration` retries.
    }
  }
  lastRegistered = false;
  return readDeviceAlerts();
}

/**
 * Retries a removal Connect has not confirmed.
 *
 * Called on launch, when the app becomes visible and when the account syncs,
 * so an offline switch-off is finished as soon as the relay is reachable. A
 * successful delete, or a relay that no longer has the row, clears the marker.
 */
export async function reconcileDeviceDeregistration(): Promise<void> {
  if (!deregistrationPending()) return;
  // Whatever Connect still has is being removed: the next registration is sent.
  rememberLastRegistration(null);
  const client = currentConnectClient();
  if (!client) return;
  try {
    await client.deregisterPushDevice(client.device.id);
    rememberDeregistrationPending(false);
    lastRegistered = false;
  } catch {
    // Still unreachable: the next launch or visibility change tries again.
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
  void nativeSetPushEnabled(false);
  lastRegistered = false;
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
  // The local switch is this device's preference for the next sign-in; the
  // native flag is "signed in and switched on", so it can never stay on here.
  void nativeSetPushEnabled(false);
  lastRegistered = false;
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

/**
 * Starts the foreground route watcher and re-registers after sign-in.
 *
 * Called once from the app shell. Re-registering on launch is what rotates an
 * FCM token that Google replaced while the app was closed.
 */
export function startDevicePush(): void {
  // Demo mode (ADR-069) registers nothing and arms no alerts.
  if (started || !deviceAlertsShell() || isDemoMode()) return;
  started = true;

  let currentThread: string | null = null;
  const foregroundThread = (): string | null => {
    const route = store.getState().ui.route;
    return route.kind === "thread" ? route.threadId : null;
  };
  const syncRoute = (): void => {
    const thread = foregroundThread();
    if (thread === currentThread) return;
    currentThread = thread;
    void setForegroundThread(thread);
  };
  syncRoute();
  store.subscribe(syncRoute);

  // The daemon publishes the finish, failure or limit itself, and that alert
  // replaces a thread's ongoing entry. A turn with no alert (the person's own
  // Stop, a grouped finish that names no thread, or one that ended while the
  // app was closed) leaves its entry behind, so every thread list the daemon
  // sends, the first one included, tells the phone which of its turns have
  // ended and it cancels those. Entries for threads the list does not name
  // stay: they may belong to another machine. Every connected computer's list
  // counts (ADR-115), not only the one in front: a turn that ended on a
  // computer in the background leaves its entry behind just the same.
  let lastLists: ReadonlyArray<{ threads: unknown; lastSyncAt: number }> = [];
  let lastReconciled: string | null = null;
  const syncTurns = (): void => {
    if (deviceAlertsPlatform() !== "android") return;
    const state = store.getState();
    // Before a computer's first list arrives, or while it is out of reach, its
    // snapshot says nothing about which turns run: a stale list could name a
    // thread as stopped that has started a new turn since.
    const ready = [state, ...Object.values(state.elsewhere)].flatMap((slice) =>
      slice.lastSyncAt !== null && slice.connection.status === "online"
        ? [{ threads: slice.threads, lastSyncAt: slice.lastSyncAt }]
        : [],
    );
    if (ready.length === 0) return;
    // Only a list change matters; the store also notifies for route, theme
    // and every other UI state.
    if (
      ready.length === lastLists.length &&
      ready.every(
        (list, index) =>
          list.threads === lastLists[index]?.threads &&
          list.lastSyncAt === lastLists[index]?.lastSyncAt,
      )
    ) {
      return;
    }
    lastLists = ready;
    // The phone's entries are keyed by the daemon's own ids, which are unique
    // per computer only: an id still working on any computer is kept.
    const working = new Set(
      ready.flatMap((list) =>
        Object.entries(list.threads)
          .filter(([, thread]) => isWorking(thread))
          .map(([threadId]) => threadId),
      ),
    );
    const stopped = [...new Set(ready.flatMap((list) => stoppedThreads(list.threads)))]
      .filter((threadId) => !working.has(threadId))
      .sort();
    const key = `${ready.map((list) => list.lastSyncAt).join(",")}\n${stopped.join("\n")}`;
    if (key === lastReconciled) return;
    lastReconciled = key;
    void nativeCancelStoppedLiveThreads(stopped);
  };
  syncTurns();
  store.subscribe(syncTurns);

  let lastPhase = "";
  const syncAccount = (): void => {
    const { phase } = remoteStore.getState();
    if (phase === lastPhase) return;
    lastPhase = phase;
    // Still reading the stored session: leave the native flag as the last
    // signed-in or signed-out moment set it. The phone may be woken for an
    // alert while the webview is still starting.
    if (phase === "loading") return;
    if (phase !== "signed_in") {
      // "Signed in and switched on": never re-arm while signed out, and drop
      // the flag the moment the session ends, however it ended.
      void nativeSetPushEnabled(false);
      return;
    }
    // A launch reaches "signed_in" only after the stored credentials load, so
    // the flag the launch turned off must come back on here for a phone whose
    // switch is on; otherwise its alerts would stay silenced until the switch
    // was flipped again.
    mirrorNativeFlag();
    void (async () => {
      await reconcileDeviceDeregistration();
      if (!devicePushEnabled()) return;
      // Registers only while the OS allows notifications, and only when
      // something changed since Connect last accepted this phone.
      await registerDeviceAlerts({ onlyIfChanged: true });
    })().catch(() => undefined);
  };
  syncAccount();
  remoteStore.subscribe(syncAccount);

  // A switch-off while offline waits for a signed-in visit to finish removing
  // the row, and a token can rotate while the app is in the background.
  // Reconcile and re-register when the app comes back.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") return;
    // A Live Update for the thread on screen may have been posted while the
    // app was in the background. The route did not change, so name the thread
    // again; the shell drops that thread's ongoing entry.
    currentThread = foregroundThread();
    void setForegroundThread(currentThread);
    if (remoteStore.getState().phase !== "signed_in") return;
    void (async () => {
      await reconcileDeviceDeregistration();
      if (!devicePushEnabled()) return;
      // A rotated token, a new app version or a permission turned off in the
      // OS settings since the last visit; an unchanged phone sends nothing.
      await registerDeviceAlerts({ onlyIfChanged: true });
    })().catch(() => undefined);
  });

  // Launch is one of the signed-in moments a pending removal is retried:
  // `syncAccount` above runs once here when the account is already signed in.
  // While signed out the flag stays off even if the switch was left on; while
  // the session is still loading, `syncAccount` decides once it resolves.
  if (remoteStore.getState().phase !== "loading") mirrorNativeFlag();
}
