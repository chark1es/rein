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
import { threadKey } from "@/lib/store/pageOwner";

export type TerminalAttach = {
  threadId: string;
  terminalId: string;
  /** The tab's label: the action's name. */
  label: string;
};

/** By {@link threadKey}: the panel of another computer's thread of that id takes none. */
let queue: { thread: string; attach: TerminalAttach }[] = [];
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of [...listeners]) listener();
}

/** Shows `terminalId` as a tab in `threadId`'s terminal panel, opening it. */
export function showTerminal(attach: TerminalAttach): void {
  const thread = threadKey(attach.threadId);
  queue = [
    ...queue.filter(
      (queued) => queued.thread !== thread || queued.attach.terminalId !== attach.terminalId,
    ),
    { thread, attach },
  ];
  emit();
  setLayout({ terminalOpen: true });
}

/** Whether a terminal is waiting to be shown in `threadId`'s panel. */
export function hasQueuedTerminal(threadId: string): boolean {
  const thread = threadKey(threadId);
  return queue.some((queued) => queued.thread === thread);
}

/** Removes and returns `threadId`'s queued terminals. */
export function takeTerminalAttaches(threadId: string): TerminalAttach[] {
  const thread = threadKey(threadId);
  const taken = queue.filter((queued) => queued.thread === thread);
  if (taken.length === 0) return [];
  queue = queue.filter((queued) => queued.thread !== thread);
  emit();
  return taken.map(({ attach }) => attach);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** How many terminals are queued for `threadId`; changes re-render. */
export function useQueuedTerminalCount(threadId: string): number {
  return useSyncExternalStore(subscribe, () => {
    const thread = threadKey(threadId);
    return queue.filter((queued) => queued.thread === thread).length;
  });
}

export function resetTerminalAttachesForTests(): void {
  queue = [];
  emit();
}
