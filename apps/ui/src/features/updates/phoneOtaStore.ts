/**
 * The phone's over-the-air interface updates in the view (ADR-120).
 *
 * The shell checks on its own at launch and on resume (at most hourly) and
 * stages a download for the next start; this store shows that state in
 * Settings → About, offers "Restart", and announces each staged update once.
 *
 * Booting it also confirms the running interface: a downloaded interface is
 * on probation until it draws its first screen, and a start that never gets
 * here rolls it back on the next launch.
 */

import { useSyncExternalStore } from "react";

import { flushDrafts } from "@/lib/drafts";
import { i18n } from "@/lib/i18n";
import { watchSafeApply } from "@/lib/platform/otaSafeApply";
import {
  OTA_STAGED_EVENT,
  type OtaBridge,
  type OtaOutcome,
  type OtaStatus,
  phoneOtaBridge,
} from "@/lib/platform/phoneOta";
import { holdsTypedWords } from "@/lib/platform/typedWords";
import { pushToast } from "@/lib/toast";

/** The staged update already announced, so a reload does not announce it again. */
const ANNOUNCED_KEY = "rein.ota.announced";

export type PhoneOtaView = {
  /** The shell's last reported state; null off the phone or before it answers. */
  status: OtaStatus | null;
  /** A command the person started that has not finished. */
  pending: "check" | "apply" | null;
  /** How the last check the person started ended, in this session. */
  outcome: OtaOutcome | null;
};

const initialView: PhoneOtaView = { status: null, pending: null, outcome: null };

let view = initialView;
let bridge: OtaBridge | null = null;
let started = false;
let stopSafeApply: (() => void) | null = null;
/** Staged ids announced in this page, for when storage is unavailable. */
const announcedHere = new Set<string>();
const listeners = new Set<() => void>();

function patch(next: Partial<PhoneOtaView>): void {
  view = { ...view, ...next };
  for (const listener of listeners) listener();
}

export function usePhoneOta<T>(selector: (value: PhoneOtaView) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(view),
    () => selector(view),
  );
}

function wasAnnounced(id: string): boolean {
  if (announcedHere.has(id)) return true;
  try {
    return window.localStorage.getItem(ANNOUNCED_KEY) === id;
  } catch {
    return false;
  }
}

function rememberAnnounced(id: string): void {
  announcedHere.add(id);
  try {
    window.localStorage.setItem(ANNOUNCED_KEY, id);
  } catch {
    // Without storage the toast may show again after a reload; nothing else.
  }
}

/**
 * Takes a status from the shell. A staged update the person has not been told
 * about gets one toast, unless they are looking at the About row already
 * (`quiet`, after a check they started there).
 *
 * `pending` in a status is the one "staged" signal: the first read at boot,
 * a read after the shell's event and the reply to a check all come through
 * here, so it does not matter which of them sees the staging first.
 */
function applyStatus(status: OtaStatus, quiet = false): void {
  patch({ status });
  const staged = status.enabled ? status.pending : null;
  if (!staged || wasAnnounced(staged.id)) return;
  rememberAnnounced(staged.id);
  if (quiet) return;
  pushToast({
    title: i18n.t("shell:ota.ready"),
    description: i18n.t("shell:ota.readyBody"),
    variant: "info",
    ttlMs: 12_000,
    action: { label: i18n.t("shell:ota.restart"), onClick: () => void applyPhoneOta() },
  });
}

async function refresh(): Promise<void> {
  if (!bridge) return;
  try {
    applyStatus(await bridge.status());
  } catch {
    // An older shell without the commands: nothing to show.
  }
}

/**
 * Connects to the shell once, from the app's first render. Does nothing off
 * the phone. When `waitForReady` is given, waits for it to resolve before
 * confirming the OTA bundle so a broken lazy core chunk stays on probation
 * and rolls back on the next launch (ADR-120).
 */
export async function startPhoneOta(
  api: OtaBridge | null = phoneOtaBridge(),
  waitForReady?: () => Promise<unknown>,
): Promise<void> {
  if (started || !api) return;
  started = true;
  bridge = api;
  // Listen first, then read: a staging that lands before the listener exists
  // is in the status read below, and one that lands after it raises the event.
  // The shell never relies on the page having listened (ADR-120).
  window.addEventListener(OTA_STAGED_EVENT, onStaged);
  if (waitForReady) {
    try {
      await waitForReady();
    } catch {
      // Leave the bundle on probation so the next launch rolls it back.
      await refresh();
      return;
    }
  }
  // The app shell and core thread view are ready: this interface works, keep it.
  await api.markHealthy().catch(() => undefined);
  await refresh();
  // From now on a staged interface also arrives at a safe return to the app,
  // not only at a cold start or a tap on Restart.
  stopSafeApply = watchSafeApply({
    document,
    apply: applyAtSafeReturn,
    holdsWords: holdsTypedWords,
  });
}

/**
 * Switches to a staged interface on its own, at a return to the app nobody is
 * in the middle of (`lib/platform/otaSafeApply.ts`). Drafts are written
 * first. Says nothing: a staged update that is still cooling down after a
 * failed start, or none at all, leaves everything as it is. The person can have
 * begun to type while the shell answered, so `isStillSafe` is asked after that.
 */
async function applyAtSafeReturn(isStillSafe: () => boolean): Promise<void> {
  if (!bridge || view.pending) return;
  let status: OtaStatus;
  try {
    status = await bridge.status();
  } catch {
    return;
  }
  patch({ status });
  if (!status.enabled || !status.pending || view.pending || !isStillSafe()) return;
  flushDrafts();
  try {
    await bridge.applyNow({ automatic: true });
  } catch {
    // Not ready after all; the next safe return or start tries again.
  }
}

function onStaged(): void {
  void refresh();
}

/** "Check for updates": downloads a newer interface if one is published. */
export async function checkPhoneOta(): Promise<void> {
  if (!bridge || view.pending) return;
  patch({ pending: "check" });
  try {
    const result = await bridge.check();
    patch({ outcome: result.outcome });
    applyStatus(result.status, true);
  } catch {
    patch({ outcome: "failed" });
  } finally {
    patch({ pending: null });
  }
}

/** "Restart": runs the staged interface now; the page reloads into it. */
export async function applyPhoneOta(): Promise<void> {
  if (!bridge || view.pending) return;
  patch({ pending: "apply" });
  try {
    await bridge.applyNow();
  } catch {
    // Nothing was staged after all (or it was removed); show what is.
    patch({ pending: null });
    await refresh();
    pushToast({ title: i18n.t("shell:ota.applyFailed"), variant: "error" });
  }
}

export function resetPhoneOtaForTests(): void {
  window.removeEventListener(OTA_STAGED_EVENT, onStaged);
  stopSafeApply?.();
  stopSafeApply = null;
  announcedHere.clear();
  view = initialView;
  bridge = null;
  started = false;
  listeners.clear();
}
