/**
 * Timing marks for how fast the app connects (ADR-113): from a cold start to
 * the daemon's first frame, and from a resume to a live link again.
 *
 * Development and debugging only. Nothing leaves the device: the marks go to
 * the browser's Performance timeline (visible in the dev tools' Performance
 * panel) and, when enabled, one `console.debug` line each. They are on in a
 * dev build, or in any build after
 * `localStorage.setItem("rein.debug.connect-timing", "1")`.
 */

const DEBUG_KEY = "rein.debug.connect-timing";

/** The marks this module records, in the order they usually happen. */
export type ConnectMark = "cold-start" | "first-frame" | "resume" | "live-again";

function enabled(): boolean {
  if (import.meta.env.DEV) return true;
  try {
    return typeof window !== "undefined" && window.localStorage?.getItem(DEBUG_KEY) === "1";
  } catch {
    return false;
  }
}

let coldStartAt: number | null = null;
let firstFrameSeen = false;
let resumeAt: number | null = null;

function now(): number {
  return typeof performance !== "undefined" ? performance.now() : Date.now();
}

function record(name: ConnectMark, from: number | null, label: string): number | null {
  const at = now();
  if (!enabled()) return from === null ? null : at - from;
  try {
    performance.mark(`rein:${name}`);
    if (from !== null) {
      performance.measure(`rein: ${label}`, { start: from, end: at });
    }
  } catch {
    // An old webview without User Timing still connects.
  }
  if (from !== null) console.debug(`[rein] ${label}: ${Math.round(at - from)} ms`);
  return from === null ? null : at - from;
}

/** The first secure dial of this page load started. */
export function markColdStart(): void {
  if (coldStartAt !== null) return;
  coldStartAt = now();
  record("cold-start", null, "");
}

/**
 * A frame from the daemon arrived. The first one after a cold start, and the
 * first one after a resume, close their measurements; returns the measured
 * ms of the one it closed (for tests), or null.
 */
export function markFrame(): number | null {
  let measured: number | null = null;
  if (!firstFrameSeen && coldStartAt !== null) {
    firstFrameSeen = true;
    measured = record("first-frame", coldStartAt, "cold start → first frame");
  }
  if (resumeAt !== null) {
    measured = record("live-again", resumeAt, "resume → live again");
    resumeAt = null;
  }
  return measured;
}

/** The app came back from the background and is checking its link. */
export function markResume(): void {
  resumeAt = now();
  record("resume", null, "");
}

/** Test hook: forgets every mark. */
export function resetConnectTimingForTests(): void {
  coldStartAt = null;
  firstFrameSeen = false;
  resumeAt = null;
}
