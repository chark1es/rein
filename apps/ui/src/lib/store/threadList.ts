import type { ThreadId, ThreadSummary } from "@/gen";

/**
 * Applying a daemon's thread list to the rows already on screen (ADR-204).
 *
 * A `list_threads` reply can land after live `thread_upserted` events that
 * were written while the daemon read it, and replacing the rows outright
 * would put the older summaries back: a thread that finished during the read
 * would show Working until its next event. A daemon that reports `head_seq`
 * read its journal head before the summaries, so any row this device holds
 * from an event above that head is newer than the list's copy and stays.
 *
 * A reload also rebuilt every row as a new object, so every row, memo and
 * cache keyed on identity redrew on each reconnect of each computer. A row
 * whose values did not change keeps the object already on screen, and a
 * reload that changed nothing keeps the whole map.
 */

/** Whether two values parsed from JSON hold the same data, nested included. */
export function sameJson(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (typeof left !== "object" || typeof right !== "object" || left === null || right === null) {
    return false;
  }
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) {
      return false;
    }
    for (let index = 0; index < left.length; index += 1) {
      if (!sameJson(left[index], right[index])) return false;
    }
    return true;
  }
  const a = left as Record<string, unknown>;
  const b = right as Record<string, unknown>;
  // A field left out and a field set to `undefined` mean the same here: the
  // wire never carries `undefined`, but a row built on this device may.
  let count = 0;
  for (const key in a) {
    if (a[key] === undefined) continue;
    count += 1;
    if (!sameJson(a[key], b[key])) return false;
  }
  for (const key in b) {
    if (b[key] !== undefined) count -= 1;
  }
  return count === 0;
}

/**
 * The rows to show once a daemon's list arrives.
 *
 * - A row this device holds from an event above `headSeq` stays, whether or
 *   not the list carries it (a thread created after the read is not in it).
 * - A listed row equal to the one on screen keeps the one on screen.
 * - Rows in `keep` (optimistic starts still in flight) stay as they are.
 * - Anything else on screen that the list leaves out is gone.
 *
 * Without `headSeq` (an older daemon) the list is taken as it is, as before,
 * apart from keeping unchanged rows' objects. When nothing changed, `current`
 * itself is returned.
 */
export function mergeThreadList(
  current: Record<ThreadId, ThreadSummary>,
  seqs: Record<ThreadId, number>,
  listed: readonly ThreadSummary[],
  headSeq: number | undefined,
  keep: readonly ThreadId[] = [],
): Record<ThreadId, ThreadSummary> {
  const newer = (threadId: ThreadId) =>
    headSeq !== undefined && (seqs[threadId] ?? 0) > headSeq;
  const next: Record<ThreadId, ThreadSummary> = {};
  for (const summary of listed) {
    const threadId = summary.thread_id;
    const held = current[threadId];
    if (held && (newer(threadId) || sameJson(held, summary))) next[threadId] = held;
    else next[threadId] = summary;
  }
  if (headSeq !== undefined) {
    for (const threadId of Object.keys(current)) {
      if (!(threadId in next) && newer(threadId)) next[threadId] = current[threadId];
    }
  }
  for (const threadId of keep) {
    const held = current[threadId];
    if (held) next[threadId] = held;
  }
  const ids = Object.keys(next);
  if (
    ids.length === Object.keys(current).length &&
    ids.every((threadId) => current[threadId] === next[threadId])
  ) {
    return current;
  }
  return next;
}
