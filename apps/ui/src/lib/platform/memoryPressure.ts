/**
 * The system says the phone is short of memory, or that the app went on the
 * list of processes it kills first.
 *
 * Android's `onTrimMemory`/`onLowMemory` and an iOS memory warning reach the
 * page as DOM events (`MainActivity.kt`, `ReinAppLife.swift`):
 *
 * - `rein-memory-pressure`: the system is short of memory (Android running
 *   low or critical, before Android 14 a moderate or complete trim, an iOS
 *   memory warning). The app lets go of everything it can read again: kept
 *   thread logs other than the ones the person needs, cached code
 *   highlighting and rendered Markdown blocks. On Android a renderer the system kills for memory takes the
 *   whole app down with it, so freeing memory early keeps the app alive.
 * - `rein-memory-trim`: Android's `TRIM_MEMORY_BACKGROUND`, which Android 14+
 *   sends after an ordinary trip away from the app. Only read-ahead logs and
 *   whatever is over the byte budget go; opened threads stay instant.
 */

/** The DOM event for real memory pressure. */
export const MEMORY_PRESSURE_EVENT = "rein-memory-pressure";
/** The DOM event for a trip to the background that only trims. */
export const MEMORY_TRIM_EVENT = "rein-memory-trim";

/**
 * Least time between two releases. Android can send several levels in a row;
 * one release frees everything a second one would, and a trim right after a
 * release frees nothing more.
 */
export const MEMORY_RELEASE_SPACING_MS = 10_000;

export type MemoryPressureEnvironment = {
  window: Pick<Window, "addEventListener" | "removeEventListener">;
  /** Frees what can be read again. */
  release: () => void;
  /** Frees read-ahead logs and whatever is over the budget. */
  trim: () => void;
  now?: () => number;
};

/**
 * Calls `release` or `trim` when the shell reports memory pressure or a trip
 * to the background. Returns a stop function.
 */
export function watchMemoryPressure({
  window,
  release,
  trim,
  now = Date.now,
}: MemoryPressureEnvironment): () => void {
  let lastRelease: number | null = null;
  let lastAny: number | null = null;
  const recent = (last: number | null, at: number) =>
    last !== null && at - last < MEMORY_RELEASE_SPACING_MS;
  const onPressure = () => {
    const at = now();
    // A trim just before does not hold back a release: it frees more.
    if (recent(lastRelease, at)) return;
    lastRelease = at;
    lastAny = at;
    release();
  };
  const onTrim = () => {
    const at = now();
    if (recent(lastAny, at)) return;
    lastAny = at;
    trim();
  };
  window.addEventListener(MEMORY_PRESSURE_EVENT, onPressure);
  window.addEventListener(MEMORY_TRIM_EVENT, onTrim);
  return () => {
    window.removeEventListener(MEMORY_PRESSURE_EVENT, onPressure);
    window.removeEventListener(MEMORY_TRIM_EVENT, onTrim);
  };
}
