/**
 * Window capture as the view sees the desktop shell (ADR-154).
 *
 * The shell owns the global shortcut, the capture and the OS permissions
 * (`apps/desktop/src-tauri/src/capture`); this module is the typed bridge to
 * its commands and its `rein://window-capture` event. The browser and the
 * phone have no bridge (`null`). Development builds opened with
 * `?mock=1&capture=<kind>` get a stand-in (`windowCaptureFixture.ts`) so
 * demo screenshots show every state.
 */

import { MOCK_ALLOWED } from "@/lib/client/config";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

export type CapturePlatform = "macos" | "windows" | "wayland" | "x11";
export type CapturePermission = "granted" | "denied" | "not_needed";
export type CapturePermissionKind = "screen_recording" | "accessibility";
export type ShortcutRegistrar = "system" | "portal" | "none";
/**
 * Why the shortcut is not active although capture is on: another app holds
 * it (`taken`), or the desktop has no portal (`portal_unavailable`) or did
 * not bind it (`declined`). An older shortcut that could not be released is
 * `CaptureStatus.shortcut_stuck`, on its own.
 */
export type ShortcutError = "taken" | "portal_unavailable" | "declined";
/** Why the shell refused a shortcut (settings.rs `ShortcutProblem`). */
export type ShortcutProblem =
  | "malformed"
  | "unsupported_key"
  | "needs_second_modifier"
  | "system_screenshot";

/**
 * The GlobalShortcuts portal's binding (mod.rs `PortalBinding`). `bound`
 * carries the desktop's own description (`trigger`) and the keys it names in
 * rein's chord form (`chord`), when they are keys rein's commands could use;
 * `verified` is false when the shell could not read the description.
 */
export type PortalBinding =
  | { state: "pending" }
  | { state: "bound"; trigger: string; chord: string | null; verified: boolean };

export type CaptureSettings = {
  enabled: boolean;
  include_app_text: boolean;
  /** rein chord form, `mod+shift+alt+c`. */
  shortcut: string;
};

export type CaptureStatus = {
  platform: CapturePlatform;
  supported: boolean;
  settings: CaptureSettings;
  registrar: ShortcutRegistrar;
  shortcut_error: ShortcutError | null;
  /**
   * An earlier shortcut could not be released: it does nothing, but its
   * keys may stay taken until rein restarts. Reported beside any
   * `shortcut_error`, never instead of it, and while capture is off too.
   */
  shortcut_stuck?: boolean;
  /**
   * Wayland: where the desktop's binding stands. Null elsewhere, while
   * capture is off, and when the portal said no (`shortcut_error`).
   */
  portal?: PortalBinding | null;
  screen_recording: CapturePermission;
  accessibility: CapturePermission;
};

export type CaptureError =
  | "own_window"
  | "no_window"
  | "screen_permission"
  | "cancelled"
  | "unsupported"
  | "failed"
  /** Capture was turned off while this one ran. */
  | "turned_off";

export type CaptureEvent =
  | { phase: "started"; id: number }
  | { phase: "ready"; id: number }
  | { phase: "failed"; id: number; error: CaptureError }
  /** Consent taken back: `capture` ends every capture, `text` drops app text. */
  | { phase: "revoked"; capture: boolean; text: boolean };

export type AppTextOutcome =
  | { state: "off" }
  | { state: "included"; text: string; truncated: boolean; timed_out: boolean }
  | { state: "not_permitted" }
  | { state: "unavailable" };

export type CaptureResult = {
  id: number;
  app_name: string | null;
  window_title: string | null;
  app_text: AppTextOutcome;
  image_bytes: number;
};

export type WindowCaptureBridge = {
  status(): Promise<CaptureStatus>;
  /**
   * Saves and re-registers; rejects with a `ShortcutProblem` for a bad chord
   * and with `"save_failed"` when the choices could not be written (turning
   * something off still applies; read `status` again).
   */
  set(settings: CaptureSettings, label: string): Promise<CaptureStatus>;
  request(kind: CapturePermissionKind): Promise<CaptureStatus>;
  openSettings(kind: CapturePermissionKind): Promise<void>;
  take(id: number): Promise<CaptureResult | null>;
  image(id: number): Promise<ArrayBuffer>;
  listen(listener: (event: CaptureEvent) => void): Promise<() => void>;
  /** Calls `listener` when the status changed on its own (the portal answered). */
  onStatus(listener: () => void): Promise<() => void>;
};

/** The default chord, as the shell has it (settings.rs `DEFAULT_SHORTCUT`). */
export const DEFAULT_CAPTURE_SHORTCUT = "mod+shift+alt+c";

export const CAPTURE_EVENT = "rein://window-capture";
export const CAPTURE_STATUS_EVENT = "rein://window-capture-status";

const SHORTCUT_PROBLEMS: readonly ShortcutProblem[] = [
  "malformed",
  "unsupported_key",
  "needs_second_modifier",
  "system_screenshot",
];

/** A shell rejection read as a shortcut problem, or null for anything else. */
export function shortcutProblemOf(error: unknown): ShortcutProblem | null {
  return SHORTCUT_PROBLEMS.find((problem) => problem === error) ?? null;
}

/** The fixture this page asked for, if a development build allows one. */
export function captureFixtureKind(): string | null {
  if (!MOCK_ALLOWED || typeof window === "undefined") return null;
  const params = new URLSearchParams(window.location.search);
  return params.get("mock") === "1" ? params.get("capture") : null;
}

/** Whether this page can capture windows: the desktop app (or its stand-in). */
export function windowCaptureOffered(): boolean {
  if (typeof window === "undefined") return false;
  if (captureFixtureKind()) return true;
  return secretShell() === "desktop" && tauriInternals() !== null;
}

let fixture: Promise<WindowCaptureBridge> | null = null;

/** The shell's window capture, or `null` on the web and the phone. */
export async function windowCaptureBridge(): Promise<WindowCaptureBridge | null> {
  if (typeof window === "undefined") return null;
  const kind = captureFixtureKind();
  if (kind) {
    fixture ??= import("./windowCaptureFixture").then((module) => module.fixtureBridge(kind));
    return fixture;
  }
  if (secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    status: () => shell.invoke<CaptureStatus>("window_capture_status"),
    set: (settings, label) =>
      shell.invoke<CaptureStatus>("window_capture_set", { settings, label }),
    request: (kind) => shell.invoke<CaptureStatus>("window_capture_request", { kind }),
    openSettings: async (kind) => {
      await shell.invoke("window_capture_open_settings", { kind });
    },
    take: (id) => shell.invoke<CaptureResult | null>("window_capture_take", { id }),
    image: (id) => shell.invoke<ArrayBuffer>("window_capture_image", { id }),
    listen: (listener) => listenOnShell<CaptureEvent>(CAPTURE_EVENT, listener),
    onStatus: (listener) => listenOnShell<unknown>(CAPTURE_STATUS_EVENT, () => listener()),
  };
}
