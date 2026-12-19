/**
 * Whether the person can see this window right now: the page is shown and
 * the window has focus, as t3code counts it before it marks a thread seen.
 *
 * Opening an unread thread tells the daemon it was visited, which clears
 * `unread` on every device. A turn that finishes in a minimised desktop
 * window, a background browser tab or a phone app put away (ADR-221) was
 * still marked read, so its unread cue never showed anywhere. Visits wait
 * for this instead, and catch up the moment it turns true.
 *
 * The notifications runtime asks the same question (`document.hasFocus()`)
 * before it holds back an alert, so the alert and the unread state agree.
 * A rein window shown beside another app but not focused counts as not
 * viewed until it is clicked, as in t3code.
 */
import { useSyncExternalStore } from "react";

/** The shell's resume event (`APP_RESUMED_EVENT` in `lib/client/client.ts`). */
const APP_RESUMED = "rein-app-resumed";

/** Shown and focused. With no document (a test, a worker) there is no window to hide. */
export function windowViewed(): boolean {
  if (typeof document === "undefined") return true;
  if (document.visibilityState === "hidden") return false;
  return typeof document.hasFocus === "function" ? document.hasFocus() : true;
}

/**
 * Calls `onChange` whenever the answer may have changed: the page shown or
 * hidden, the window focused or left, and the phone shell's resume (the same
 * signals `lib/platform/appAway.ts` watches). Returns the stop function.
 */
export function watchWindowViewed(onChange: () => void): () => void {
  if (typeof document === "undefined" || typeof window === "undefined") return () => undefined;
  document.addEventListener("visibilitychange", onChange);
  window.addEventListener("focus", onChange);
  window.addEventListener("blur", onChange);
  window.addEventListener("pageshow", onChange);
  window.addEventListener(APP_RESUMED, onChange);
  return () => {
    document.removeEventListener("visibilitychange", onChange);
    window.removeEventListener("focus", onChange);
    window.removeEventListener("blur", onChange);
    window.removeEventListener("pageshow", onChange);
    window.removeEventListener(APP_RESUMED, onChange);
  };
}

/** {@link windowViewed}, kept current. */
export function useWindowViewed(): boolean {
  return useSyncExternalStore(watchWindowViewed, windowViewed, () => true);
}
