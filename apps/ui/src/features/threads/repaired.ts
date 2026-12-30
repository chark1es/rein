/**
 * Conversations that became readable again in this app (ADR-302). They take no
 * message until the daemon's next start, which only the app that asked knows: the
 * thread's summary says nothing of it. Kept by the daemon's run, so another run,
 * or another computer, never matches.
 */
import { useSyncExternalStore } from "react";
import type { ThreadId } from "@/gen";

const repaired = new Set<string>();
const listeners = new Set<() => void>();
const keyOf = (boot: string, id: ThreadId) => `${boot} ${id}`;

export function noteRepaired(boot: string | null, id: ThreadId): void {
  if (boot === null) return;
  repaired.add(keyOf(boot, id));
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Whether the run `boot` of the daemon has this conversation for reading only. */
export function useIsRepaired(boot: string | null | undefined, id: ThreadId): boolean {
  const read = () => !!boot && repaired.has(keyOf(boot, id));
  return useSyncExternalStore(subscribe, read, read);
}
