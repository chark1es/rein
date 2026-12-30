import { useSyncExternalStore } from "react";

import type { ThreadId } from "@/gen";
import type { MachineKey } from "./machines";

/**
 * Why a computer refused the message that is still in a thread's box
 * (ADR-315). The toast that says so goes after some seconds, and the person may
 * be in another thread by then. It stays here, in memory, until they send
 * again, close it or empty the box. A refused message that left the box is a
 * row in the thread and says why itself (`PendingMessage.why`).
 */
export type RefusedSend = {
  /** The send that was refused, so an older one never clears a newer reason. */
  id: string;
  why: string;
};

const refused = new Map<string, RefusedSend>();
const listeners = new Set<() => void>();

const keyOf = (machine: MachineKey | null, threadId: ThreadId) =>
  `${machine ?? ""}\u0000${threadId}`;

function announce(): void {
  for (const listener of [...listeners]) listener();
}

export function noteRefusedSend(
  machine: MachineKey | null,
  threadId: ThreadId,
  send: RefusedSend,
): void {
  refused.set(keyOf(machine, threadId), send);
  announce();
}

/** Forgets the thread's reason: only that of send `id`, when one is named. */
export function forgetRefusedSend(
  machine: MachineKey | null,
  threadId: ThreadId,
  id?: string,
): void {
  const key = keyOf(machine, threadId);
  const now = refused.get(key);
  if (!now || (id !== undefined && now.id !== id)) return;
  refused.delete(key);
  announce();
}

export function refusedSend(machine: MachineKey | null, threadId: ThreadId): RefusedSend | null {
  return refused.get(keyOf(machine, threadId)) ?? null;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useRefusedSend(machine: MachineKey | null, threadId: ThreadId): RefusedSend | null {
  const read = () => refusedSend(machine, threadId);
  return useSyncExternalStore(subscribe, read, read);
}

export function resetRefusedSendsForTests(): void {
  refused.clear();
  announce();
}
