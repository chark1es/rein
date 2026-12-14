/**
 * Terminals the daemon opened on a thread's behalf (a `rein.json` action,
 * ADR-147) that the thread's terminal panel should show as tabs.
 *
 * A caller queues one and opens the panel; the panel takes the queue for its
 * thread when it mounts or when the queue changes, so a request made before
 * the panel exists still arrives.
 */
import { useSyncExternalStore } from "react";

import { setLayout } from "@/lib/store/appStore";

export type TerminalAttach = {
  threadId: string;
  terminalId: string;
  /** The tab's label: the action's name. */
  label: string;
};

let queue: TerminalAttach[] = [];
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of [...listeners]) listener();
}

/** Shows `terminalId` as a tab in `threadId`'s terminal panel, opening it. */
export function showTerminal(attach: TerminalAttach): void {
  queue = [
    ...queue.filter(
      (queued) => !(queued.threadId === attach.threadId && queued.terminalId === attach.terminalId),
    ),
    attach,
  ];
  emit();
  setLayout({ terminalOpen: true });
}

/** Whether a terminal is waiting to be shown in `threadId`'s panel. */
export function hasQueuedTerminal(threadId: string): boolean {
  return queue.some((queued) => queued.threadId === threadId);
}

/** Removes and returns `threadId`'s queued terminals. */
export function takeTerminalAttaches(threadId: string): TerminalAttach[] {
  const taken = queue.filter((queued) => queued.threadId === threadId);
  if (taken.length === 0) return taken;
  queue = queue.filter((queued) => queued.threadId !== threadId);
  emit();
  return taken;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** How many terminals are queued for `threadId`; changes re-render. */
export function useQueuedTerminalCount(threadId: string): number {
  return useSyncExternalStore(
    subscribe,
    () => queue.filter((queued) => queued.threadId === threadId).length,
  );
}

export function resetTerminalAttachesForTests(): void {
  queue = [];
  emit();
}
