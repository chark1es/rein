/**
 * The pairing QR scanner (`tauri-plugin-barcode-scanner`), phone app only.
 *
 * The plugin checks the camera permission instead of asking for it, so the
 * prompt comes from the core permission command first. A refusal is its own
 * error, so the Add a computer screen can say how to turn the camera back on.
 *
 * The preview runs windowed: the plugin puts the camera behind a transparent
 * webview, and the Add a computer screen draws its own frame and Cancel button
 * over it (`ScanOverlay`). Full-screen mode would put the camera above the
 * page, with no way out on iOS and none but Back on Android.
 */

import { isHostedWeb } from "./hosted";

type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
};

type ScanResult = { content: string };

/** The camera permission was refused; scanning cannot start until it is allowed. */
export class CameraDeniedError extends Error {
  constructor() {
    super("camera denied");
    this.name = "CameraDeniedError";
  }
}

/** The person closed the camera. Not an error: nothing is shown for it. */
export class ScanCancelledError extends Error {
  constructor() {
    super("scan cancelled");
    this.name = "ScanCancelledError";
  }
}

/** No camera here: a browser standing in for the phone app (`?shell=phone`). */
export class ScanUnavailableError extends Error {
  constructor() {
    super("scanner unavailable");
    this.name = "ScanUnavailableError";
  }
}

function internals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" ? candidate : null;
}

/** Tauri mobile plugins reject with `{ message }` objects, not `Error`s. */
export function describeScanError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

/** The plugin's rejection when `cancel` stops a scan (Android and iOS). */
function isCancelled(error: unknown): boolean {
  return describeScanError(error).trim().toLowerCase() === "cancelled";
}

/**
 * Whether the permission answer, read after the prompt, means no camera.
 * Android answers `prompt-with-rationale` when "Don't allow" was pressed
 * once (it may still ask again) and `denied` once it will not; neither
 * lets the camera open. `prompt` would mean the prompt never settled.
 */
function isRefusal(state: string | undefined): boolean {
  return state === "denied" || state === "prompt-with-rationale" || state === "prompt";
}

/**
 * Opens the camera and resolves the text of the first QR code it reads.
 * Rejects with {@link ScanCancelledError} when {@link cancelScan} stops it.
 *
 * Windowed: the preview sits behind the webview, so the page must be see-
 * through while it runs (the `q-scanning` class on `<html>` does that).
 */
/**
 * Whether a QR scan can be offered. The hosted web app (ADR-098) has no
 * scanner plugin and no decoder of its own; its computers on the same account
 * need no QR, and one on another relay takes a link or code instead. A
 * browser standing in for the phone (`?shell=phone`) keeps the button, which
 * explains that this browser cannot scan.
 */
export function scannerAvailable(): boolean {
  return !isHostedWeb();
}

export async function scanQrCode(options: { onOpen?: () => void } = {}): Promise<string> {
  const tauri = internals();
  if (!tauri) throw new ScanUnavailableError();
  const permission = await tauri.invoke<{ camera?: string } | string | null>(
    "plugin:barcode-scanner|request_permissions",
  );
  const state = typeof permission === "string" ? permission : permission?.camera;
  if (isRefusal(state)) throw new CameraDeniedError();
  // The page goes see-through now, as the camera opens behind it.
  options.onOpen?.();
  try {
    const result = await tauri.invoke<ScanResult>("plugin:barcode-scanner|scan", {
      windowed: true,
      formats: ["QR_CODE"],
    });
    return result.content.trim();
  } catch (error) {
    if (isCancelled(error)) throw new ScanCancelledError();
    throw error;
  }
}

/** Closes the camera; the pending {@link scanQrCode} rejects as cancelled. */
export async function cancelScan(): Promise<void> {
  try {
    await internals()?.invoke("plugin:barcode-scanner|cancel");
  } catch {
    // No scan running: nothing to close.
  }
}

/** Opens this app's page in the system settings, where the camera can be allowed. */
export async function openCameraSettings(): Promise<void> {
  await internals()?.invoke("plugin:barcode-scanner|open_app_settings");
}
