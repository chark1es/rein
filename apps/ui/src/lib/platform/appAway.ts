/**
 * When the Android app counts as put away (ADR-221).
 *
 * Android keeps the WebView's JavaScript running after the app leaves the
 * screen, until the OS freezes the process, so every connection kept probing,
 * folding and saving at full rate for nobody. Alerts reach the phone through
 * FCM whatever the page does (docs/mobile-notifications.md). Once the page
 * has been hidden for {@link APP_AWAY_AFTER_MS}, the store goes into its
 * put-away mode (`setAppAway`); the page shown again brings it straight back.
 * A short trip (a picker, a permission dialog) never gets that far.
 *
 * iOS suspends the app itself soon after it leaves the screen, so this runs
 * on Android only.
 */

/** How long the page stays hidden before the app counts as put away. */
export const APP_AWAY_AFTER_MS = 30_000;

/** What this watches: the page, the shell's resume event, and the store's switch. */
export type AppAwayEnvironment = {
  document: Pick<Document, "visibilityState" | "addEventListener" | "removeEventListener">;
  /** Where the shell dispatches `rein-app-resumed`, which also means back. */
  window?: Pick<Window, "addEventListener" | "removeEventListener">;
  setAway: (away: boolean) => void;
};

/** The shell's resume event (`APP_RESUMED_EVENT` in `lib/client/client.ts`). */
const APP_RESUMED = "rein-app-resumed";

/**
 * Watches the page's visibility and calls `setAway` when the app is put away
 * and when it is back. Returns a function that stops watching (and brings the
 * app back if it was away).
 */
export function watchAppAway({ document, window, setAway }: AppAwayEnvironment): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let away = false;
  const clear = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  const back = () => {
    clear();
    if (!away) return;
    away = false;
    setAway(false);
  };
  const onVisibility = () => {
    if (document.visibilityState === "visible") {
      back();
      return;
    }
    if (timer !== null || away) return;
    timer = setTimeout(() => {
      timer = null;
      if (document.visibilityState === "visible") return;
      away = true;
      setAway(true);
    }, APP_AWAY_AFTER_MS);
  };
  document.addEventListener("visibilitychange", onVisibility);
  window?.addEventListener(APP_RESUMED, back);
  // Already hidden when the watch starts (a launch into the background).
  if (document.visibilityState === "hidden") onVisibility();
  return () => {
    document.removeEventListener("visibilitychange", onVisibility);
    window?.removeEventListener(APP_RESUMED, back);
    back();
  };
}
