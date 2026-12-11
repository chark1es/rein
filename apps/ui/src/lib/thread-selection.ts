import type { ThreadId, ThreadSummary } from "@/gen";
import { isWorking } from "@/lib/inbox";
import { splitThreadId } from "@/lib/store/machines";

/**
 * The thread whose project the IDE and the right panel follow.
 *
 * A thread route sets the selection. The /ide deep link has no thread of its
 * own, so it falls back to the first thread that is actually working — that is
 * the project the editor should open. A selection of another computer's
 * thread (a merged-list id, ADR-134) is none of the front's threads, and no
 * other thread stands in for it.
 */
export function activeThread(
  threads: Record<ThreadId, ThreadSummary>,
  selectedThreadId: ThreadId | null,
): ThreadSummary | null {
  if (selectedThreadId) {
    if (splitThreadId(selectedThreadId).machine !== null) return null;
    const selected = threads[selectedThreadId];
    if (selected) return selected;
  }
  const working = Object.values(threads)
    .filter(isWorking)
    .sort((a, b) => b.last_activity.localeCompare(a.last_activity));
  return working[0] ?? null;
}
