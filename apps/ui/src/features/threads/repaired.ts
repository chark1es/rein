/**
 * Conversations that became readable again in this app (ADR-302). They take no
 * message until the daemon's next start, which only the app that asked knows: the
 * thread's summary says nothing of it. Kept by the daemon's run, so another run,
 * or another computer, never matches.
 */
import { useSyncExternalStore } from "react";
import type { ThreadId } from "@/gen";

/** Each with whether its work stays on hold: the next start changes nothing about that. */
const repaired = new Map<string, { isOnHold: boolean }>();
const listeners = new Set<() => void>();
const keyOf = (boot: string, id: ThreadId) => `${boot} ${id}`;

export function noteRepaired(boot: string | null, id: ThreadId, isOnHold = false): void {
  if (boot === null) return;
  repaired.set(keyOf(boot, id), { isOnHold });
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The conversation, if the run `boot` of the daemon has it for reading only; else null. */
export function useRepaired(
  boot: string | null | undefined,
  id: ThreadId,
): { isOnHold: boolean } | null {
  const read = () => (boot ? (repaired.get(keyOf(boot, id)) ?? null) : null);
  return useSyncExternalStore(subscribe, read, read);
}
