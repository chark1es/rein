/**
 * The system share sheet (ADR-118).
 *
 * The phone shells ask their native bridge (`share_text`): Android's WebView
 * has no `navigator.share`, and the iOS bridge opens the same sheet either
 * way. In a browser on a phone or tablet the Web Share API opens it. The
 * desktop app and desktop browsers get no Share button: Copy covers them, and
 * a share target list on a computer is rarely where a reply goes.
 */

import { deviceAlertsPlatform } from "./push";
import { tauriInternals } from "./tauri";

export type ShareRoute = "native" | "web" | null;

type WebShare = {
  share?: (data: { title?: string; text?: string; files?: File[] }) => Promise<void>;
  canShare?: (data: { files: File[] }) => boolean;
};

/** How this device can share, or null when it offers no share sheet here. */
export function shareRoute(): ShareRoute {
  if (typeof window === "undefined") return null;
  if (deviceAlertsPlatform() !== null) return "native";
  if (tauriInternals()) return null;
  const share = (window.navigator as WebShare).share;
  if (typeof share !== "function") return null;
  // A touch-first device: the sheet is how a phone or tablet moves text on.
  return window.matchMedia?.("(hover: none)").matches ? "web" : null;
}

/** Whether {@link shareFile} can open a sheet here; a browser may share only text. */
export function canShareFiles(): boolean {
  const route = shareRoute();
  if (route !== "web") return route === "native";
  const probe = new File(["x"], "image.png", { type: "image/png" });
  return (window.navigator as WebShare).canShare?.({ files: [probe] }) ?? false;
}

export type ShareResult = "shared" | "cancelled" | "failed";

/** The most the phone shells take of one file (`share_file.rs`). */
export const SHARE_FILE_MAX = 50 * 1024 * 1024;

/**
 * Opens the share sheet with `text`. A person closing the sheet is
 * `cancelled`, not a failure; `failed` carries no message because the caller
 * words its own.
 */
export async function shareText(text: string, title?: string): Promise<ShareResult> {
  const route = shareRoute();
  if (route === null) return "failed";
  return settle(async () => {
    if (route === "native") {
      await tauriInternals()?.invoke<null>("share_text", { text, title: title ?? null });
    } else {
      await (window.navigator as WebShare).share?.(title ? { title, text } : { text });
    }
  });
}

/**
 * Opens the share sheet with a file: another app, or the system's own Save
 * Image (ADR-260). The phone shells get the bytes as base64, since Android's
 * IPC carries text only, and share a copy from their cache. Turning a large file
 * into that takes a while: once `signal` is given up nothing is written or opened.
 */
export async function shareFile(file: File, signal?: AbortSignal): Promise<ShareResult> {
  const route = shareRoute();
  if (route === null) return "failed";
  return settle(async () => {
    if (signal?.aborted) throw new DOMException("", "AbortError");
    if (route === "native") {
      const data = await base64Of(file);
      if (signal?.aborted) throw new DOMException("", "AbortError");
      const mime = file.type || "application/octet-stream";
      await tauriInternals()?.invoke<null>("share_file", { name: file.name, mime, data });
    } else {
      await (window.navigator as WebShare).share?.({ files: [file] });
    }
  });
}

function base64Of(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1] ?? "");
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

async function settle(open: () => Promise<void>): Promise<ShareResult> {
  try {
    await open();
    return "shared";
  } catch (error) {
    return error instanceof DOMException && error.name === "AbortError" ? "cancelled" : "failed";
  }
}
