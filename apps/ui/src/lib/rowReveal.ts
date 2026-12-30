/**
 * Asks the thread list to bring a thread's row into view, for an open that
 * did not start on the list: the keyboard, the palette, an alert or a link.
 *
 * It is asked for, never worked out from the route changing. A click on a
 * row, a settle that moves on, and a draft that becomes a thread when its
 * first message goes out all change the route too, and the person is not
 * looking for the row then, so the list must hold still.
 */
import { splitThreadId } from "@/lib/store/machines";

/** A row that has not turned up by then (its list still loading) is let go. */
const REVEAL_WITHIN_MS = 2_000;

let wanted: { threadId: string; machine: string | null; at: number } | null = null;

/** The thread (any merged-list id) about to be opened should be seen in the list. */
export function askRowReveal(id: string): void {
  wanted = { ...splitThreadId(id), at: Date.now() };
}

/** Whether the open thread's row is still to be shown; `front` is the computer in front. */
export function rowRevealAsked(openId: string, front: string | null): boolean {
  if (wanted === null) return false;
  if (Date.now() - wanted.at > REVEAL_WITHIN_MS) {
    wanted = null;
    return false;
  }
  const open = splitThreadId(openId);
  return open.threadId === wanted.threadId && (open.machine ?? front) === (wanted.machine ?? front);
}

export function rowRevealDone(): void {
  wanted = null;
}
