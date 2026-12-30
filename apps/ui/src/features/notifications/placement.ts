/**
 * Manual placements (settle and un-settle), as the store announces them.
 *
 * A "Finished" notification is only ever the daemon's own lifecycle
 * transition. When a person settles or un-settles a thread, that is a
 * placement, not a completion; the notifier must stop attributing a
 * remembered live completion to whatever update follows. The store calls this after the
 * daemon accepts the move, so a rejected move leaves no placement note. The
 * notifier drops what it was holding for that thread.
 *
 * This tiny module exists so the store does not have to import the notifier
 * (which reads the store) and create a cycle.
 */

import type { ThreadId, ThreadTab } from "@/gen";

const listeners = new Set<(threadId: ThreadId) => void>();

/**
 * Whether an older daemon's tab move (`set_thread_tab`) is a manual
 * placement the notifier should hear about: Done is its un-settle and
 * Settled its settle. Working is its pin toggle, which is not a placement.
 */
export function isPlacementMove(tab: ThreadTab): boolean {
  return tab === "done" || tab === "settled";
}

/**
 * Subscribes to manual placements; returns the unsubscribe. A listener is given
 * the thread's fixed id (`fixedThreadId`), which names its computer: settling
 * the open thread moves on at the press, so another computer can be in front by
 * the time the daemon answers, and a plain id would then name its thread.
 */
export function onManualPlacement(listener: (threadId: ThreadId) => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Called by the store when the person moves a thread by hand. */
export function noteManualPlacement(threadId: ThreadId): void {
  for (const listener of listeners) listener(threadId);
}
