/**
 * What the phone app opens on (ADR-083).
 *
 * The phone always opens on its thread list, as T3 Code's app does. This
 * module only answers whether there is anything to connect to: a computer
 * picked through rein-connect, a direct LAN/Tailscale pairing, or a daemon URL
 * and token. With none of them, home shows "No computer connected" and no
 * socket is opened; there is no setup screen in front of the app.
 *
 * Pure apart from reading the shell, so the decision is unit-tested without a
 * phone.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import type { BootConfig } from "@/lib/client/config";
import { isHostedWeb } from "./hosted";

/**
 * Debug builds also offer the daemon URL + access token form, tucked under
 * "Connect by URL" on the Add a computer screen. Both operands are build-time
 * constants: `vite build` for a release folds this to `false` and drops the
 * form, while `bun run dev` and `scripts/mobile-android.sh build` (which sets
 * `VITE_REIN_DEV_CONNECT=1` for its debug APKs) keep it.
 */
export const DEV_CONNECT = import.meta.env.DEV || import.meta.env.VITE_REIN_DEV_CONNECT === "1";

/** Same build-time test as `MOCK_ALLOWED` in `lib/client/config.ts`. */
const DEV_BUILD = import.meta.env.DEV || import.meta.env.VITE_REIN_MOCK === "1";

function tauriMobile(): boolean {
  if (typeof window === "undefined") return false;
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } })
    .__TAURI_INTERNALS__;
  return (
    typeof internals?.invoke === "function" &&
    /Android|iPhone|iPad|iPod/i.test(window.navigator.userAgent)
  );
}

/**
 * The Android or iOS app. In development a browser can stand in for it with
 * `?shell=phone`, which is how the onboarding screens are screenshotted; a
 * release build ignores the parameter.
 */
export function isPhoneApp(): boolean {
  if (tauriMobile()) return true;
  if (!DEV_BUILD || typeof window === "undefined") return false;
  return new URLSearchParams(window.location.search).get("shell") === "phone";
}

/** Where the client will connect, decided from the boot configuration alone. */
export type ConnectionTarget = "demo" | "mock" | "remote" | "secure" | "daemon" | "none";

export function connectionTarget(config: BootConfig, demo = isDemoMode()): ConnectionTarget {
  if (demo) return "demo";
  if (config.mock) return "mock";
  // A machine picked through rein-connect; it may be dialed directly, over
  // Tailscale or through the relay (ADR-031), but it is one target.
  if (config.remote) return "remote";
  // A direct QR waiting to pair, or a daemon key pinned by an earlier one.
  if (config.secure) return "secure";
  // A daemon URL with its access token (the dev form, or `rein://connect`).
  if (config.token !== null) return "daemon";
  return "none";
}

/**
 * Whether this app has a daemon of its own to fall back on: the desktop app's
 * local daemon, or the daemon a plain browser page was opened from. The phone
 * app and the hosted web app (ADR-098) have none; they only use computers
 * picked through rein-connect or paired directly.
 */
export function hasLocalDaemon(): boolean {
  return !isPhoneApp() && !isHostedWeb();
}

/**
 * Whether an app without a local daemon has no computer to talk to. Desktop
 * and a daemon-served browser page always have one.
 */
export function needsComputer(config: BootConfig, noLocal = !hasLocalDaemon()): boolean {
  return noLocal && connectionTarget(config) === "none";
}
