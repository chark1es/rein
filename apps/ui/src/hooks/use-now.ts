import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import { visibleInterval } from "@/lib/visibleInterval";

/**
 * A clock for relative labels. Coarse by design: nothing ticks per second.
 *
 * It stops while the page is hidden and jumps to the real time when it is
 * shown again. `null` stops it: a countdown with nothing to count passes
 * `null` rather than redrawing every second for nothing.
 */
export function useNow(intervalMs: number | null = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  const stopped = useRef(intervalMs === null);
  useEffect(() => {
    if (intervalMs === null) {
      stopped.current = true;
      return;
    }
    // A clock that was stopped shows the real time the moment it starts.
    if (stopped.current) {
      stopped.current = false;
      setNow(Date.now());
    }
    return visibleInterval(() => setNow(Date.now()), intervalMs);
  }, [intervalMs]);
  return now;
}

/** The clock every {@link useClockText} reads: one timer, however many labels there are. */
const labels = new Set<() => void>();
let labelNow = 0;
let stopLabels: (() => void) | null = null;

function subscribeLabel(listener: () => void): () => void {
  if (stopLabels === null) {
    labelNow = Date.now();
    stopLabels = visibleInterval(() => {
      labelNow = Date.now();
      for (const label of [...labels]) label();
    }, 30_000);
  }
  labels.add(listener);
  return () => {
    labels.delete(listener);
    if (labels.size > 0) return;
    stopLabels?.();
    stopLabels = null;
  };
}

/**
 * Words that depend on the time ("5m"), read again every half minute; the
 * component draws again only when they changed. For a label in a long list,
 * whose rows must not all redraw for the clock (ADR-296).
 */
export function useClockText(words: (now: number) => string): string {
  // Before the first label subscribes, no timer has read the time yet.
  return useSyncExternalStore(subscribeLabel, () =>
    words(stopLabels === null ? Date.now() : labelNow),
  );
}

/** The longest delay `setTimeout` keeps; a longer one fires at once. */
const MAX_TIMEOUT_MS = 2_147_483_647;

/** The earliest snooze that wakes after `now`, or `null` when none does. */
export function nextSnoozeWake(
  threads: Iterable<{ snoozed_until?: string | null | undefined }>,
  now: number,
): number | null {
  let next: number | null = null;
  for (const thread of threads) {
    const wake = thread.snoozed_until ? Date.parse(thread.snoozed_until) : Number.NaN;
    if (!(wake > now)) continue;
    if (next === null || wake < next) next = wake;
  }
  return next;
}

/**
 * The thread list's clock: the coarse 30-second clock, which also advances
 * the moment a snooze wakes (T3's `useSnoozeWakeClock`), so a woken thread
 * leaves Snoozed on time without a per-second tick.
 */
export function useInboxNow(
  threads: Iterable<{ snoozed_until?: string | null | undefined }>,
): number {
  const coarse = useNow();
  const [woke, setWoke] = useState(0);
  const now = Math.max(coarse, woke);
  const next = nextSnoozeWake(threads, now);
  // biome-ignore lint/correctness/useExhaustiveDependencies: woke re-arms a capped timer
  useEffect(() => {
    if (next === null) return;
    const wait = next - Date.now();
    const capped = wait > MAX_TIMEOUT_MS;
    // Past a wake, jump to the real time: every wake that passed meanwhile
    // (a laptop asleep) counts at once. A capped timer only moves the clock,
    // which arms the next one.
    const timer = setTimeout(
      () => setWoke(capped ? Date.now() : Math.max(Date.now(), next)),
      Math.max(0, Math.min(MAX_TIMEOUT_MS, wait)),
    );
    return () => clearTimeout(timer);
  }, [next, woke]);
  return now;
}
