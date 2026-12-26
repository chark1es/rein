/**
 * The browser tab's title counts unread threads, like T3 Code's web app:
 * `(3) rein`. A tab in the background is how a browser user notices a
 * finished turn when system notifications are off (ADR-098).
 *
 * Only a browser tab does this; the desktop and phone shells have their own
 * window title and badge.
 */
import { useEffect } from "react";
import type { ThreadSummary } from "@/gen";
import { isArchived, isSnoozed, isUnread } from "@/lib/inbox";
import { tauriInternals } from "@/lib/platform/tauri";
import { useApp } from "@/lib/store/appStore";
import { everyThreadScoped } from "@/lib/store/machines";

export const TAB_TITLE = "rein";

/**
 * Threads that want the person: unread and not snoozed. A side chat has no
 * row to clear it from, so it never counts; its parent's panel shows it. An
 * archived thread has no row either.
 */
export function unreadCount(threads: Iterable<ThreadSummary>, now: number): number {
  let count = 0;
  for (const thread of threads) {
    if (thread.side_chat_of != null || isArchived(thread)) continue;
    if (isUnread(thread) && !isSnoozed(thread, now)) count += 1;
  }
  return count;
}

/** `rein`, or `(n) rein` with unread threads; 99+ past that. */
export function tabTitle(count: number): string {
  if (count <= 0) return TAB_TITLE;
  return `(${count > 99 ? "99+" : count}) ${TAB_TITLE}`;
}

/** Counts worked out by {@link unreadCountOf}; for tests. */
export const unreadCountStats = { counted: 0 };

let lastUnread: {
  threads: Record<string, ThreadSummary>;
  count: number;
  /** When the count can next change with the same threads: the first snooze to wake. */
  until: number;
} | null = null;

/**
 * {@link unreadCount} of a thread map, kept while the map is the same object
 * and no snooze in it has woken. The tab title asks on every store update;
 * the map changes only when a summary does, so most updates cost a lookup
 * instead of a pass over every thread.
 */
export function unreadCountOf(threads: Record<string, ThreadSummary>, now: number): number {
  if (lastUnread !== null && lastUnread.threads === threads && now < lastUnread.until) {
    return lastUnread.count;
  }
  unreadCountStats.counted += 1;
  const rows = Object.values(threads);
  let until = Number.POSITIVE_INFINITY;
  for (const thread of rows) {
    const wake = thread.snoozed_until ? Date.parse(thread.snoozed_until) : Number.NaN;
    if (wake > now && wake < until) until = wake;
  }
  const count = unreadCount(rows, now);
  lastUnread = { threads, count, until };
  return count;
}

/** Keeps `document.title` in step with the unread count, in a browser tab. */
export function useUnreadTabTitle(): void {
  // Every connected computer's threads (ADR-115).
  const count = useApp((state) => unreadCountOf(everyThreadScoped(state), Date.now()));
  useEffect(() => {
    if (typeof document === "undefined" || tauriInternals()) return;
    document.title = tabTitle(count);
  }, [count]);
}
