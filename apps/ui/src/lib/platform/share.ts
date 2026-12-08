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

type WebShare = { share?: (data: { title?: string; text?: string }) => Promise<void> };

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

export type ShareResult = "shared" | "cancelled" | "failed";

/**
 * Opens the share sheet with `text`. A person closing the sheet is
 * `cancelled`, not a failure; `failed` carries no message because the caller
 * words its own.
 */
export async function shareText(text: string, title?: string): Promise<ShareResult> {
  const route = shareRoute();
  try {
    if (route === "native") {
      const shell = tauriInternals();
      if (!shell) return "failed";
      await shell.invoke<null>("share_text", { text, title: title ?? null });
      return "shared";
    }
    if (route === "web") {
      const share = (window.navigator as WebShare).share;
      if (!share) return "failed";
      await share.call(window.navigator, title ? { title, text } : { text });
      return "shared";
    }
    return "failed";
  } catch (error) {
    return error instanceof DOMException && error.name === "AbortError" ? "cancelled" : "failed";
  }
}
