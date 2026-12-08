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
import { isSnoozed, isUnread } from "@/lib/inbox";
import { tauriInternals } from "@/lib/platform/tauri";
import { useApp } from "@/lib/store/appStore";
import { everyThreadScoped } from "@/lib/store/machines";

export const TAB_TITLE = "rein";

/**
 * Threads that want the person: unread and not snoozed. A side chat has no
 * row to clear it from, so it never counts; its parent's panel shows it.
 */
export function unreadCount(threads: Iterable<ThreadSummary>, now: number): number {
  let count = 0;
  for (const thread of threads) {
    if (thread.side_chat_of != null) continue;
    if (isUnread(thread) && !isSnoozed(thread, now)) count += 1;
  }
  return count;
}

/** `rein`, or `(n) rein` with unread threads; 99+ past that. */
export function tabTitle(count: number): string {
  if (count <= 0) return TAB_TITLE;
  return `(${count > 99 ? "99+" : count}) ${TAB_TITLE}`;
}

/** Keeps `document.title` in step with the unread count, in a browser tab. */
export function useUnreadTabTitle(): void {
  // Every connected computer's threads (ADR-115).
  const count = useApp((state) => unreadCount(Object.values(everyThreadScoped(state)), Date.now()));
  useEffect(() => {
    if (typeof document === "undefined" || tauriInternals()) return;
    document.title = tabTitle(count);
  }, [count]);
}
