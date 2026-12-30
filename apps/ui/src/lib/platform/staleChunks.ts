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
 * Code fetched ahead of need ({@link followImport}) never reloads a page that
 * works: whoever opens that screen asks for it again. Nor does anything while
 * the page holds words that are nowhere else, or other unfinished work: the
 * screen then offers Retry. A start that fails before
 * this module runs is public/theme-boot.js's.
 */

import { isBusy } from "./otaSafeApply";
import { holdsTypedWords, watchTypedWords } from "./typedWords";

/** How long after a reload another failure counts as the same outage. */
export const RELOAD_WINDOW_MS = 60_000;

const RELOADED_AT_KEY = "rein.staleChunkReloadAt";

/**
 * The imports a screen's loader follows, each to its own end: a screen's code
 * and its texts fail one after the other, and each says so to the window.
 */
let following = 0;
const wantedFailures = new WeakSet<object>();
const aheadFailures = new WeakSet<object>();

/**
 * Follows one import of a screen. If it fails while nobody waits for the screen
 * (`wanted` is false), that is no reason to reload the page.
 */
export function followImport(load: Promise<unknown>, wanted: () => boolean): void {
  following += 1;
  load.then(
    () => {
      following -= 1;
    },
    (error: unknown) => {
      following -= 1;
      if (error instanceof Error) (wanted() ? wantedFailures : aheadFailures).add(error);
    },
  );
}

/** Whether the page loads again without costing anybody something. */
function losesNothing(): boolean {
  return !isBusy() && !holdsTypedWords();
}

/**
 * Loads the page again because the person asked for a screen that does not
 * load. The browser asks first when that would lose what they typed.
 */
export function reloadPage(host: Window = window): void {
  if (!losesNothing()) {
    const ask = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      // Browsers from before 2023 ask only for this.
      event.returnValue = true;
    };
    host.addEventListener("beforeunload", ask, { once: true });
    setTimeout(() => host.removeEventListener("beforeunload", ask), 1_000);
  }
  host.location.reload();
}

type Host = Pick<Window, "addEventListener" | "removeEventListener" | "sessionStorage"> & {
  location: Pick<Location, "reload">;
};

/** Listens for chunks that fail to load; returns the way to stop. */
export function recoverFromStaleChunks(host: Host = window, now: () => number = Date.now) {
  const onPreloadError = (event: Event) => {
    const { payload } = event as Event & { payload?: unknown };
    if (following > 0 && payload instanceof Error) {
      // Whose failure it is shows once it has reached the loader that asked.
      // Two screens can wait for the same texts: one that is wanted decides.
      setTimeout(() => {
        const ahead = aheadFailures.has(payload) && !wantedFailures.has(payload);
        if (!ahead && reloadAllowed(host, now())) host.location.reload();
      }, 0);
      return;
    }
    if (!reloadAllowed(host, now())) return;
    event.preventDefault();
    host.location.reload();
  };
  host.addEventListener("vite:preloadError", onPreloadError);
  const stopWatching = watchTypedWords(host);
  return () => {
    host.removeEventListener("vite:preloadError", onPreloadError);
    stopWatching();
  };
}

/** Whether this failure may reload the page, recording the reload if so. */
function reloadAllowed(host: Pick<Host, "sessionStorage">, at: number): boolean {
  if (!losesNothing()) return false;
  try {
    const last = Number(host.sessionStorage.getItem(RELOADED_AT_KEY) ?? 0);
    if (Number.isFinite(last) && at - last < RELOAD_WINDOW_MS) return false;
    host.sessionStorage.setItem(RELOADED_AT_KEY, String(at));
    return true;
  } catch {
    return false;
  }
}
