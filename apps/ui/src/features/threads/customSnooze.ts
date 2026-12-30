/**
 * Which threads the Custom snooze dialog is open for (T3's
 * `requestCustomSnooze`). The menus, the palette and the snooze shortcut
 * open it; the dialog snoozes every thread it was opened for.
 */
import { useSyncExternalStore } from "react";

import type { ThreadId } from "@/gen";
import { type OfFront, ofFront, whileFront } from "@/lib/store/pageOwner";

let open: OfFront<readonly ThreadId[]> | null = null;
const listeners = new Set<() => void>();

function set(next: readonly ThreadId[] | null): void {
  open = next && ofFront(next);
  for (const listener of listeners) listener();
}

/** Opens Custom snooze for these threads. */
export function openCustomSnooze(threadIds: readonly ThreadId[]): void {
  if (threadIds.length > 0) set([...threadIds]);
}

export function closeCustomSnooze(): void {
  set(null);
}

/** The threads the dialog is open for, or `null` while it is closed. */
export function useCustomSnooze(): readonly ThreadId[] | null {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => whileFront(open),
    () => whileFront(open),
  );
}
