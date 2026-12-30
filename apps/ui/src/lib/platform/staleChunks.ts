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
 *
 * Code fetched ahead of need ({@link loadAhead}) never reloads a page that
 * works: whoever opens that screen asks for it again. A start that fails before
 * this module runs is public/theme-boot.js's.
 */

/** How long after a reload another failure counts as the same outage. */
export const RELOAD_WINDOW_MS = 60_000;

const RELOADED_AT_KEY = "rein.staleChunkReloadAt";

/** How many loads ahead are on their way, and what those that failed failed with. */
let ahead = 0;
const aheadFailures = new WeakSet<object>();

/**
 * Follows a load nobody waits for yet. When it fails and `wanted` is still
 * false, its failure is not one to reload for. Rejects as `load` does.
 */
export async function loadAhead<T>(load: Promise<T>, wanted: () => boolean): Promise<T> {
  ahead += 1;
  try {
    return await load;
  } catch (error) {
    if (!wanted()) {
      // A screen's loader wraps what the import failed with.
      for (let at = error; at instanceof Error; at = at.cause) aheadFailures.add(at);
    }
    throw error;
  } finally {
    ahead -= 1;
  }
}

type Host = Pick<Window, "addEventListener" | "removeEventListener" | "sessionStorage"> & {
  location: Pick<Location, "reload">;
};

/** Listens for chunks that fail to load; returns the way to stop. */
export function recoverFromStaleChunks(host: Host = window, now: () => number = Date.now) {
  const onPreloadError = (event: Event) => {
    const { payload } = event as Event & { payload?: unknown };
    if (ahead > 0 && payload instanceof Error) {
      // Whose failure it is shows once it has reached the load that asked.
      setTimeout(() => {
        if (!aheadFailures.has(payload) && reloadAllowed(host, now())) host.location.reload();
      }, 0);
      return;
    }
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
