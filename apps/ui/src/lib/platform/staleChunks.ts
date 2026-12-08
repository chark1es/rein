/**
 * Recovers from code that is no longer there (ADR-114).
 *
 * The editor, the terminal and Usage load on first use. A window opened
 * before a deploy (the hosted app at /app/, or a phone WebView kept open
 * across an update) asks for chunk names the new build no longer has, and
 * gets a 404. Vite reports that as `vite:preloadError`; the cure is to load
 * the page again, which fetches the new index and the new names.
 *
 * It reloads once. A second failure within {@link RELOAD_WINDOW_MS} of that
 * reload is a real outage (offline, a broken deploy): the page is left as it
 * is, and the screen that failed offers Retry instead of the app reloading
 * in a loop. Where the guard cannot be written (storage refused), it never
 * reloads, for the same reason.
 */

/** How long after a reload another failure counts as the same outage. */
export const RELOAD_WINDOW_MS = 60_000;

const RELOADED_AT_KEY = "rein.staleChunkReloadAt";

type Host = Pick<Window, "addEventListener" | "removeEventListener" | "sessionStorage"> & {
  location: Pick<Location, "reload">;
};

/** Listens for chunks that fail to load; returns the way to stop. */
export function recoverFromStaleChunks(host: Host = window, now: () => number = Date.now) {
  const onPreloadError = (event: Event) => {
    if (!reloadAllowed(host, now())) return;
    event.preventDefault();
    host.location.reload();
  };
  host.addEventListener("vite:preloadError", onPreloadError);
  return () => host.removeEventListener("vite:preloadError", onPreloadError);
}

/** Whether this failure may reload the page, recording the reload if so. */
function reloadAllowed(host: Pick<Host, "sessionStorage">, at: number): boolean {
  try {
    const last = Number(host.sessionStorage.getItem(RELOADED_AT_KEY) ?? 0);
    if (Number.isFinite(last) && at - last < RELOAD_WINDOW_MS) return false;
    host.sessionStorage.setItem(RELOADED_AT_KEY, String(at));
    return true;
  } catch {
    return false;
  }
}
