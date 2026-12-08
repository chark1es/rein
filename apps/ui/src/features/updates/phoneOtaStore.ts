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

import { i18n } from "@/lib/i18n";
import {
  OTA_STAGED_EVENT,
  type OtaBridge,
  type OtaOutcome,
  type OtaStatus,
  phoneOtaBridge,
} from "@/lib/platform/phoneOta";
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

function announcedId(): string | null {
  try {
    return window.localStorage.getItem(ANNOUNCED_KEY);
  } catch {
    return null;
  }
}

function rememberAnnounced(id: string): void {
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
 */
function applyStatus(status: OtaStatus, quiet = false): void {
  patch({ status });
  const staged = status.enabled ? status.pending : null;
  if (!staged || announcedId() === staged.id) return;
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
 * the phone.
 */
export async function startPhoneOta(api: OtaBridge | null = phoneOtaBridge()): Promise<void> {
  if (started || !api) return;
  started = true;
  bridge = api;
  // The app shell has rendered: this interface works, keep it (ADR-120).
  await api.markHealthy().catch(() => undefined);
  window.addEventListener(OTA_STAGED_EVENT, () => void refresh());
  await refresh();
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
  view = initialView;
  bridge = null;
  started = false;
  listeners.clear();
}
