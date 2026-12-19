/**
 * The system says the phone is short of memory.
 *
 * Android's `onTrimMemory` and an iOS memory warning reach the page as the
 * `rein-memory-pressure` DOM event (`MainActivity.kt`, `ReinAppLife.swift`).
 * The app then lets go of what it can read again: kept thread logs other than
 * the ones the person needs, and cached code highlighting. On Android a
 * renderer the system kills for memory takes the whole app down with it, so
 * freeing memory early keeps the app alive.
 */

/** The DOM event the phone shells raise. */
export const MEMORY_PRESSURE_EVENT = "rein-memory-pressure";

/**
 * Least time between two releases. Android can send several levels in a row;
 * one release frees everything a second one would.
 */
export const MEMORY_RELEASE_SPACING_MS = 10_000;

export type MemoryPressureEnvironment = {
  window: Pick<Window, "addEventListener" | "removeEventListener">;
  /** Frees what can be read again. */
  release: () => void;
  now?: () => number;
};

/** Calls `release` when the shell reports memory pressure. Returns a stop function. */
export function watchMemoryPressure({
  window,
  release,
  now = Date.now,
}: MemoryPressureEnvironment): () => void {
  let last: number | null = null;
  const onPressure = () => {
    const at = now();
    if (last !== null && at - last < MEMORY_RELEASE_SPACING_MS) return;
    last = at;
    release();
  };
  window.addEventListener(MEMORY_PRESSURE_EVENT, onPressure);
  return () => window.removeEventListener(MEMORY_PRESSURE_EVENT, onPressure);
}
