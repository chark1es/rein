/**
 * A `localhost` link in a thread's messages (ADR-148). It means the thread's
 * computer, so it opens inside rein rather than in the system browser:
 *
 * - the desktop app on macOS or Windows opens it in the Browser tab, which
 *   reaches another computer's server through the preview tunnel;
 * - the phone app, the hosted web app and Linux open the Preview tab's server
 *   list (ADR-158), where the phone opens the page on the device.
 *
 * Kept small and free of the browser's code, which loads with its tab.
 */

import { secretShell } from "@/lib/platform/secrets";
import { getState, PREVIEW_EVENT, setPanelTab } from "@/lib/store/appStore";

/** Whether `href` is an `http(s)` address on this computer's loopback. */
export function isLocalLink(href: string | undefined): boolean {
  if (!href) return false;
  return /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d{1,5})?([/?#]|$)/i.test(href.trim());
}

/** Whether this app has the built-in browser (the desktop shell on macOS or Windows). */
export function hasBuiltInBrowser(): boolean {
  if (typeof navigator === "undefined" || secretShell() !== "desktop") return false;
  return !/Linux/i.test(navigator.userAgent);
}

type Pending = { threadId: string; url: string };
let pending: Pending | null = null;
const listeners = new Set<() => void>();

/** Opens a local link for the thread in front; false when there is none. */
export function openLocalLink(href: string): boolean {
  const route = getState().ui.route;
  if (route.kind !== "thread") return false;
  const threadId = route.threadId;
  if (hasBuiltInBrowser()) {
    pending = { threadId, url: href.trim() };
    setPanelTab("browser");
    for (const listener of [...listeners]) listener();
    return true;
  }
  setPanelTab("preview");
  window.dispatchEvent(new CustomEvent(PREVIEW_EVENT, { detail: { threadId } }));
  return true;
}

/** The link waiting for `threadId`'s Browser tab, if any; it is used up. */
export function takeLocalLink(threadId: string): string | null {
  if (pending?.threadId !== threadId) return null;
  const url = pending.url;
  pending = null;
  return url;
}

export function onLocalLink(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
