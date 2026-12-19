/**
 * The phone shell's over-the-air interface updates (ADR-120,
 * docs/mobile-ota.md), as the view sees them.
 *
 * The phone app downloads a signed newer build of this interface and runs it
 * from its next start. These are the shell's `ota_*` commands; anywhere else
 * (desktop, a browser, the hosted web app) there is no bridge.
 */

import { isPhoneApp } from "./phoneStart";
import { tauriInternals } from "./tauri";

/** A downloaded bundle waiting for the next start. */
export type OtaPending = {
  id: string;
  /** Unix seconds. */
  createdAt: number;
  uiVersion: string;
};

/** `ota_status` (apps/mobile/src-tauri/src/ota/runtime.rs `OtaStatus`). */
export type OtaStatus = {
  enabled: boolean;
  /** The installed app's version. */
  appVersion: string;
  fingerprint: string | null;
  /** Which interface this start runs. */
  source: "embedded" | "ota";
  activeId: string | null;
  /** Unix seconds. */
  activeCreatedAt: number | null;
  pending: OtaPending | null;
  /** Unix milliseconds. */
  lastCheckAt: number | null;
  lastError: string | null;
  checking: boolean;
  /** A bundle this start went back from because it never drew a screen. */
  rolledBack: string | null;
};

export type OtaOutcome = "staged" | "upToDate" | "failed" | "skipped";

/** The DOM event the shell raises when a download is staged (`STAGED_EVENT`). */
export const OTA_STAGED_EVENT = "rein-ota-staged";

export type OtaBridge = {
  status(): Promise<OtaStatus>;
  check(): Promise<{ outcome: OtaOutcome; status: OtaStatus }>;
  /**
   * Switches to the staged interface and reloads. `automatic` is the
   * interface's own switch at a safe return to the app, which leaves an
   * update that once failed to start staged until its cooldown is over.
   */
  applyNow(options?: { automatic?: boolean }): Promise<void>;
  markHealthy(): Promise<void>;
};

/** The phone shell's commands, or null off the phone. */
export function phoneOtaBridge(): OtaBridge | null {
  if (!isPhoneApp()) return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    status: () => shell.invoke<OtaStatus>("ota_status"),
    check: () => shell.invoke<{ outcome: OtaOutcome; status: OtaStatus }>("ota_check"),
    applyNow: (options) =>
      shell.invoke<void>("ota_apply_now", options?.automatic ? { automatic: true } : undefined),
    markHealthy: () => shell.invoke<void>("ota_mark_healthy"),
  };
}

/**
 * The short form of a bundle id (`<unix seconds>-<commit>`): the commit's
 * first seven characters, as git shows it.
 */
export function shortBundleId(id: string): string {
  const dash = id.indexOf("-");
  return (dash >= 0 ? id.slice(dash + 1) : id).slice(0, 7);
}
