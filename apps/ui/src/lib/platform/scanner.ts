/**
 * The pairing QR scanner (`tauri-plugin-barcode-scanner`), phone app only.
 *
 * The plugin checks the camera permission instead of asking for it, so the
 * prompt comes from the core permission command first. A refusal is its own
 * error, so the Add a computer screen can say how to turn the camera back on.
 */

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

/**
 * Opens the camera and resolves the text of the first QR code it reads.
 *
 * Not windowed: the plugin draws its own full-screen preview above the page.
 * Windowed mode puts the preview behind a transparent webview, and every
 * surface of the app is opaque, so the camera would run unseen.
 */
export async function scanQrCode(): Promise<string> {
  const tauri = internals();
  if (!tauri) throw new ScanUnavailableError();
  const permission = await tauri.invoke<{ camera?: string } | string | null>(
    "plugin:barcode-scanner|request_permissions",
  );
  const state = typeof permission === "string" ? permission : permission?.camera;
  if (state === "denied") throw new CameraDeniedError();
  const result = await tauri.invoke<ScanResult>("plugin:barcode-scanner|scan", {
    windowed: false,
    formats: ["QR_CODE"],
  });
  return result.content.trim();
}

/** Opens this app's page in the system settings, where the camera can be allowed. */
export async function openCameraSettings(): Promise<void> {
  await internals()?.invoke("plugin:barcode-scanner|open_app_settings");
}
